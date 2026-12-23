//! The page behind an invitation's link, `/invite?id=…` (71-04).

use api::game::InvitationPreviewDto;
use dioxus::prelude::*;
use game_wire::{GameId, SeatId};

use crate::app::{Failure, get, invite_id_from_url, strip_invite_from_url};
use crate::client::{Client, Link, LinkAnswer, use_held};
use crate::edition_label::edition_label;

/// The invitation whose link opened the app, until it is answered or put away.
#[derive(Clone, Copy, PartialEq)]
pub struct Invitation {
    id: Signal<Option<String>>,
    preview: Signal<Option<Result<InvitationPreviewDto, String>>>,
    /// The seat, once this page has claimed the link for the visitor.
    claimed: Signal<Option<(GameId, SeatId)>>,
}

/// Reads the link's invitation, and again when somebody signs in: the server
/// tells only a signed-in visitor that the seat is already theirs.
pub fn use_invitation(client: Client) -> Invitation {
    let id = use_held(invite_id_from_url);
    let mut preview = use_held(|| None);
    let mut claimed = use_held(|| None);
    let token = use_memo(move || client.token());
    use_effect(move || {
        let (Some(id), token) = (id(), token()) else {
            return;
        };
        // Whoever claimed it here may not be who is signed in now.
        claimed.set(None);
        spawn(async move {
            let url = format!("{}/invitations/{id}/preview", client.server_url.peek());
            let answer: Result<InvitationPreviewDto, Failure> = get(&url, token.as_deref()).await;
            preview.set(Some(answer.map_err(|failure| failure.sentence())));
        });
    });
    Invitation {
        id,
        preview,
        claimed,
    }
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

    /// The invitation as the server is to be told of it.
    fn link(&self, id: &str, preview: &InvitationPreviewDto) -> Link {
        if let Some((game, seat)) = (self.claimed)() {
            return Link::Claimed(game, seat);
        }
        match preview {
            InvitationPreviewDto::Yours { game_id, seat } => {
                Link::Claimed(GameId(game_id.clone()), SeatId(*seat))
            }
            _ => Link::Unclaimed(id.to_string()),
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

/// Asks a signed-in visitor what they say to the invitation. Nothing proves
/// the visitor is the person who was emailed, and somebody else's account may
/// be signed in on this browser, so the link is claimed only by an answer, and
/// closing the page sends nothing (71-07, *The page behind an invitation
/// link*).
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
            None => {
                let link = invitation.link(&id, &preview);
                // Once it is theirs it waits in their list whatever they do
                // here, so there is nothing to put off.
                let is_unclaimed = matches!(link, Link::Unclaimed(_));
                let answer = move |answer| {
                    client.answer_link(
                        link.clone(),
                        answer,
                        move |game, seat| {
                            let mut claimed = invitation.claimed;
                            claimed.set(Some((game, seat)));
                        },
                        move || invitation.put_away(),
                    )
                };
                let (accept, decline, later) = (answer.clone(), answer.clone(), answer);
                rsx! {
                    button {
                        class: "modal-close",
                        r#type: "button",
                        title: "Close without answering",
                        aria_label: "Close without answering",
                        onclick: move |_| invitation.put_away(),
                        "✕"
                    }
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
                        if is_unclaimed {
                            button {
                                class: "toggle-button toggle-button-muted",
                                disabled: is_loading,
                                title: "Keep it in your list of invitations",
                                onclick: move |_| later(LinkAnswer::Later),
                                "Decide later"
                            }
                        }
                        button {
                            class: "toggle-button toggle-button-muted",
                            disabled: is_loading,
                            onclick: move |_| decline(LinkAnswer::Decline),
                            "Decline"
                        }
                        button {
                            class: "toggle-button",
                            disabled: is_loading,
                            onclick: move |_| accept(LinkAnswer::Accept),
                            "Accept"
                        }
                    }
                }
            }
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
