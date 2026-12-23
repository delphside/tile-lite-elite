//! The page behind an invitation's link, `/invite?id=…` (71-04).

use api::game::InvitationPreviewDto;
use dioxus::prelude::*;
use game_wire::{GameId, SeatId};

use crate::app::{Failure, get, invite_id_from_url, strip_invite_from_url};
use crate::client::Client;
use crate::edition_label::edition_label;

/// The invitation whose link opened the app, until it is answered or put away.
#[derive(Clone, Copy, PartialEq)]
pub struct Invitation {
    id: Signal<Option<String>>,
    preview: Signal<Option<Result<InvitationPreviewDto, String>>>,
}

/// Reads the link's invitation, and again when somebody signs in: the server
/// tells only a signed-in visitor that the seat is already theirs.
pub fn use_invitation(client: Client) -> Invitation {
    let id = use_signal(invite_id_from_url);
    let mut preview = use_signal(|| None);
    let token = use_memo(move || client.token());
    use_effect(move || {
        let (Some(id), token) = (id(), token()) else {
            return;
        };
        spawn(async move {
            let url = format!("{}/invitations/{id}/preview", client.server_url.peek());
            let answer: Result<InvitationPreviewDto, Failure> = get(&url, token.as_deref()).await;
            preview.set(Some(answer.map_err(|failure| failure.sentence())));
        });
    });
    Invitation { id, preview }
}

impl Invitation {
    /// What the sign-in form says of it to a visitor who has not signed in.
    pub fn notice(&self) -> Option<String> {
        self.id.read().as_ref()?;
        match self.preview.read().as_ref()? {
            Ok(preview) => Some(match unavailable(preview) {
                Some(why) => format!("{why} Log in or register to start a game of your own."),
                None => format!(
                    "{} — log in or register below to accept.",
                    invites_you(preview)
                ),
            }),
            Err(error) => Some(error.clone()),
        }
    }

    fn put_away(mut self) {
        self.id.set(None);
        self.preview.set(None);
        strip_invite_from_url();
    }
}

fn invites_you(preview: &InvitationPreviewDto) -> String {
    match preview {
        InvitationPreviewDto::Open { inviter, .. } => {
            format!("{inviter} invited you to play Tile Lite Elite")
        }
        _ => "You are invited to play Tile Lite Elite".to_string(),
    }
}

/// Why the seat behind the link cannot be had, if it cannot. Never who has it
/// (INV-8).
fn unavailable(preview: &InvitationPreviewDto) -> Option<String> {
    match preview {
        InvitationPreviewDto::Open { .. } | InvitationPreviewDto::Yours { .. } => None,
        InvitationPreviewDto::Spent { inviter } => Some(format!(
            "This invitation from {inviter} is no longer available: it has been used or withdrawn."
        )),
        InvitationPreviewDto::Aborted { inviter } => {
            Some(format!("{inviter}'s game has been called off."))
        }
        InvitationPreviewDto::Started { inviter } => {
            Some(format!("{inviter}'s game has already started."))
        }
    }
}

/// Asks a signed-in visitor whether to take the seat. It is the one place they
/// can back out, including where somebody else's account was already signed in
/// on this browser: nothing proves the visitor is the person who was emailed,
/// so the link is claimed only when they say so.
#[component]
pub fn InvitationPage(client: Client, invitation: Invitation) -> Element {
    let (Some(id), Some(_)) = ((invitation.id)(), client.token()) else {
        return rsx! {};
    };
    let is_loading = (client.is_loading)();
    let body = match (invitation.preview)() {
        None => rsx! {
            p { class: "modal-copy", "Loading invitation..." }
        },
        Some(Err(error)) => put_away_only(invitation, &error),
        Some(Ok(preview)) => match unavailable(&preview) {
            Some(why) => put_away_only(invitation, &why),
            None => rsx! {
                h2 { class: "modal-title", "Game invitation" }
                p { class: "modal-copy", "{invites_you(&preview)}." }
                if let InvitationPreviewDto::Open { variant, seats_filled, seats_total, .. } = &preview {
                    p { class: "modal-copy",
                        "{edition_label(variant)}, {seats_filled} of {seats_total} seats taken."
                    }
                }
                if let Some(error) = (client.error_message)() {
                    p { class: "error-banner", "{error}" }
                }
                div { class: "modal-actions",
                    button {
                        class: "toggle-button toggle-button-muted",
                        onclick: move |_| invitation.put_away(),
                        "Not now"
                    }
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| {
                            let done = move || invitation.put_away();
                            match &preview {
                                InvitationPreviewDto::Yours { game_id, seat } => {
                                    client.accept_claimed(GameId(game_id.clone()), SeatId(*seat), done)
                                }
                                _ => client.accept_link(id.clone(), done),
                            }
                        },
                        "Accept"
                    }
                }
            },
        },
    };
    rsx! {
        div { class: "modal-backdrop",
            div { class: "auth-panel modal-card", {body} }
        }
    }
}

fn put_away_only(invitation: Invitation, why: &str) -> Element {
    rsx! {
        h2 { class: "modal-title", "Invitation unavailable" }
        p { class: "modal-copy", "{why}" }
        div { class: "modal-actions",
            button {
                class: "toggle-button",
                onclick: move |_| invitation.put_away(),
                "Dismiss"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_that_cannot_be_followed_says_why_and_never_who() {
        let inviter = || "Alice".to_string();
        for (preview, expected) in [
            (
                InvitationPreviewDto::Open {
                    inviter: inviter(),
                    game_id: "g".into(),
                    variant: "official".into(),
                    seats_filled: 1,
                    seats_total: 2,
                },
                None,
            ),
            (
                InvitationPreviewDto::Yours {
                    game_id: "g".into(),
                    seat: 2,
                },
                None,
            ),
            (
                InvitationPreviewDto::Spent { inviter: inviter() },
                Some("no longer available"),
            ),
            (
                InvitationPreviewDto::Aborted { inviter: inviter() },
                Some("called off"),
            ),
            (
                InvitationPreviewDto::Started { inviter: inviter() },
                Some("already started"),
            ),
        ] {
            let said = unavailable(&preview);
            match expected {
                None => assert_eq!(said, None, "{preview:?}"),
                Some(words) => assert!(said.unwrap().contains(words), "{preview:?}"),
            }
        }
    }
}
