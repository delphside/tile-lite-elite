//! The page behind an invitation's link, `/invite?id=…` (71-04).

use api::game::InvitationPreviewDto;
use dioxus::core::Task;
use dioxus::prelude::*;
use game_wire::GameId;

use crate::app::{Failure, invite_id_from_url, sleep_ms, strip_invite_from_url};
use crate::client::{Client, use_held};
use crate::edition_label::edition_label;

/// Where a link leads the visitor following it.
#[derive(Debug, Clone, PartialEq)]
enum Destination {
    /// The invitation's page, which shows this.
    Page(Found),
    /// The game the account signed in holds a seat in, having accepted the
    /// invitation (INV-8).
    Game(GameId),
}

/// What the invitation's page shows.
#[derive(Debug, Clone, PartialEq)]
enum Found {
    /// An invitation anybody holding the link may answer.
    Offer(Offer),
    /// Why the invitation can no longer be answered. Never who answered it
    /// (INV-8).
    Unavailable(String),
    /// The visitor has just declined it.
    Declined,
}

#[derive(Debug, Clone, PartialEq)]
struct Offer {
    inviter: String,
    /// The address the invitation was sent to.
    invited: Option<String>,
    variant: String,
    seats_filled: u8,
    seats_total: u8,
}

impl Offer {
    fn invites(&self) -> String {
        let invited = self.invited.as_deref().unwrap_or("you");
        format!("{} invited {invited} to play Tile Lite Elite", self.inviter)
    }
}

impl From<InvitationPreviewDto> for Destination {
    fn from(preview: InvitationPreviewDto) -> Self {
        let found = match preview {
            InvitationPreviewDto::Open {
                inviter,
                invited_email,
                variant,
                seats_filled,
                seats_total,
                ..
            } => Found::Offer(Offer {
                inviter,
                invited: invited_email,
                variant,
                seats_filled,
                seats_total,
            }),
            InvitationPreviewDto::Yours { game_id, .. } => return Self::Game(GameId(game_id)),
            InvitationPreviewDto::Spent { inviter } => Found::Unavailable(format!(
                "This invitation from {inviter} is no longer available: it has been used or \
                 withdrawn."
            )),
            InvitationPreviewDto::Aborted { inviter } => {
                Found::Unavailable(format!("{inviter}'s game has been called off."))
            }
            InvitationPreviewDto::Started { inviter } => {
                Found::Unavailable(format!("{inviter}'s game has already started."))
            }
        };
        Self::Page(found)
    }
}

/// What a visitor is signing in for, from the invitation's page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SigningIn {
    /// To accept as the account they choose, which signing in then does.
    ToAccept,
    /// To see whether a used link is one they accepted themselves.
    ToSeeIt,
}

/// The invitation whose link opened the app, until it is answered or put away.
#[derive(Clone, Copy, PartialEq)]
pub struct Invitation {
    client: Client,
    id: Signal<Option<String>>,
    found: Signal<Option<Result<Found, String>>>,
    /// What the server said to the last answer, where it refused it.
    refused: Signal<Option<String>>,
    reading: CopyValue<Option<Task>>,
    signing_in: Signal<Option<SigningIn>>,
}

/// Reads the link's invitation once it is known whether anybody is signed in,
/// and again when that changes: the server tells only a signed-in visitor that
/// they have accepted it, and their link then opens the game (INV-8). While the
/// server is away or busy it is asked again.
pub fn use_invitation(client: Client, is_session_known: Signal<bool>) -> Invitation {
    let id = use_held(invite_id_from_url);
    let mut invitation = Invitation {
        client,
        id,
        found: use_held(|| None),
        refused: use_held(|| None),
        reading: use_hook(|| CopyValue::new(None)),
        signing_in: use_held(|| None),
    };
    let token = use_memo(move || client.token());
    // Setting a signal to what it holds already wakes its readers; a memo does
    // not pass that on.
    let is_session_known = use_memo(move || *is_session_known.read());
    use_effect(move || {
        let (_, is_known, _) = (id(), is_session_known(), token());
        invitation.found.set(None);
        invitation.refused.set(None);
        invitation.stop_reading();
        if is_known {
            invitation.read();
        }
    });
    invitation
}

impl Invitation {
    /// Reads what the link is for this visitor, in place of any reading still
    /// under way. A reading that fails says nothing against an offer already
    /// shown, unless it says that the link names no invitation.
    fn read(mut self) {
        self.stop_reading();
        let Some(link) = self.id.peek().clone() else {
            return;
        };
        let task = spawn(async move {
            loop {
                let answer = self.client.preview(&link).await;
                let retry_ms = answer.as_ref().err().and_then(Failure::retry_ms);
                let is_gone = matches!(answer, Err(Failure::NotTheirs { .. }));
                let answer = match answer.map(Destination::from) {
                    Ok(Destination::Game(game)) => {
                        self.client.select(game);
                        return self.put_away();
                    }
                    Ok(Destination::Page(shown)) => Ok(shown),
                    Err(failure) => Err(failure.sentence()),
                };
                let is_offered = matches!(*self.found.peek(), Some(Ok(Found::Offer(_))));
                if answer.is_ok() || is_gone || !is_offered {
                    self.found.set(Some(answer));
                }
                let Some(retry_ms) = retry_ms else { return };
                sleep_ms(retry_ms).await;
            }
        });
        self.reading.set(Some(task));
    }

    fn stop_reading(mut self) {
        if let Some(reading) = self.reading.write().take() {
            reading.cancel();
        }
    }

    /// Whether the invitation is what a visitor who is not signed in should
    /// see, and not the sign-in form.
    pub fn comes_before_signing_in(&self) -> bool {
        self.id.read().is_some() && self.signing_in.read().is_none()
    }

    /// What the sign-in form says of an invitation that signing in accepts.
    pub fn notice(&self) -> Option<String> {
        self.id.read().as_ref()?;
        if *self.signing_in.read() != Some(SigningIn::ToAccept) {
            return None;
        }
        Some(match self.found.read().as_ref() {
            Some(Ok(Found::Offer(offer))) => {
                format!("{}. Log in or register to accept.", offer.invites())
            }
            Some(Ok(Found::Unavailable(why))) => why.clone(),
            _ => "Log in or register to accept the invitation.".to_string(),
        })
    }

    /// Whether the visitor came to the sign-in form from the invitation, and so
    /// may go back to it.
    pub fn is_signing_in(&self) -> bool {
        self.id.read().is_some() && self.signing_in.read().is_some()
    }

    /// Shows the sign-in form. A refusal already read is about the account
    /// before.
    fn sign_in(mut self, why: SigningIn) {
        self.signing_in.set(Some(why));
        self.client.error_message.set(None);
        self.refused.set(None);
    }

    pub fn stop_signing_in(mut self) {
        self.signing_in.set(None);
    }

    /// Does what the visitor signed in for: they chose to accept before they
    /// chose the account.
    pub fn on_signed_in(mut self) {
        if self.signing_in.replace(None) == Some(SigningIn::ToAccept) {
            self.accept();
        }
    }

    fn accept(mut self) {
        self.refused.set(None);
        if let Some(id) = self.id.peek().clone() {
            self.client
                .accept_link(id, move || self.put_away(), move |why| self.on_refused(why));
        }
    }

    fn decline(mut self) {
        self.refused.set(None);
        if let Some(id) = self.id.peek().clone() {
            self.client.decline_link(
                id,
                move || {
                    self.stop_reading();
                    self.found.set(Some(Ok(Found::Declined)));
                },
                move |why| self.on_refused(why),
            );
        }
    }

    /// After a refusal the link may no longer be what the page shows. Its
    /// visitor may even hold the seat already: an accept whose answer was lost
    /// is refused when it is sent again after the start.
    fn on_refused(mut self, why: String) {
        if self.id.peek().is_none() {
            // The page is closed, so the main screen says it.
            return self.client.error_message.set(Some(why));
        }
        self.refused.set(Some(why));
        self.read();
    }

    fn put_away(mut self) {
        self.id.set(None);
        self.found.set(None);
        self.signing_in.set(None);
        strip_invite_from_url();
    }
}

/// Asks whoever followed the link what they say to the invitation, before
/// anybody signs in. Only accepting takes an account, and since somebody
/// else's may be signed in on this browser, the page names the one it would
/// accept as. Closing the page sends nothing (INV-2).
#[component]
pub fn InvitationPage(
    invitation: Invitation,
    /// The server has not yet been able to say whether a stored session is
    /// still good.
    is_checking_session: bool,
    on_log_out: EventHandler<()>,
) -> Element {
    let client = invitation.client;
    let account = client
        .session
        .read()
        .as_ref()
        .map(|session| session.display_name.clone());
    if (invitation.id)().is_none() || (account.is_none() && (invitation.signing_in)().is_some()) {
        return rsx! {};
    }
    let is_loading = client.is_loading();
    let body = match (invitation.found)() {
        None if is_checking_session => rsx! {
            p { class: "modal-copy",
                "Still checking whether you are signed in. Waiting for the server."
            }
        },
        None => rsx! {
            p { class: "modal-copy", "Loading invitation..." }
        },
        Some(Err(why)) => rsx! {
            p { class: "modal-copy", "{why}" }
        },
        Some(Ok(Found::Unavailable(why))) => rsx! {
            p { class: "modal-copy", "{why}" }
            if account.is_none() {
                p { class: "modal-copy", "If you accepted the invitation, log in to open the game." }
                div { class: "modal-choices",
                    button {
                        class: "toggle-button",
                        onclick: move |_| invitation.sign_in(SigningIn::ToSeeIt),
                        "Log in"
                    }
                }
            }
        },
        Some(Ok(Found::Declined)) => rsx! {
            p { class: "modal-copy", "You have declined this invitation." }
        },
        Some(Ok(Found::Offer(offer))) => rsx! {
            p { class: "modal-copy", "{offer.invites()}." }
            p { class: "modal-copy",
                "{edition_label(&offer.variant)}, {offer.seats_filled} of {offer.seats_total} seats taken."
            }
            if let Some(error) = (invitation.refused)().or((client.error_message)()) {
                p { class: "error-banner", "{error}" }
            }
            div { class: "modal-choices",
                if let Some(account) = account {
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| invitation.accept(),
                        "Accept as {account}"
                    }
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| {
                            invitation.sign_in(SigningIn::ToAccept);
                            on_log_out.call(());
                        },
                        "Accept as another account"
                    }
                } else {
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| invitation.sign_in(SigningIn::ToAccept),
                        "Accept"
                    }
                }
                button {
                    class: "toggle-button",
                    disabled: is_loading,
                    onclick: move |_| invitation.decline(),
                    "Decline"
                }
            }
        },
    };
    let close = match (invitation.found)() {
        Some(Ok(Found::Offer(_))) => "Decide later",
        _ => "Close",
    };
    rsx! {
        div { class: "modal-backdrop",
            div { class: "auth-panel modal-card",
                button {
                    class: "modal-close",
                    r#type: "button",
                    title: "Close the invitation",
                    aria_label: "Close the invitation",
                    onclick: move |_| invitation.put_away(),
                    "✕"
                }
                h2 { class: "modal-title", "Game invitation" }
                {body}
                div { class: "modal-choices",
                    button {
                        class: "toggle-button toggle-button-muted",
                        onclick: move |_| invitation.put_away(),
                        "{close}"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// INV-2 and INV-6: an invitation that can still be answered names who
    /// sent it and the address it was sent to.
    #[test]
    fn an_offer_names_the_inviter_and_the_invited_address() {
        let open = |invited_email: Option<&str>| {
            let preview = InvitationPreviewDto::Open {
                inviter: "Alice".into(),
                game_id: "g".into(),
                variant: "official".into(),
                seats_filled: 1,
                seats_total: 2,
                invited_email: invited_email.map(String::from),
            };
            match Destination::from(preview) {
                Destination::Page(Found::Offer(offer)) => offer.invites(),
                found => panic!("not an offer: {found:?}"),
            }
        };
        assert_eq!(
            open(Some("bob@example.test")),
            "Alice invited bob@example.test to play Tile Lite Elite"
        );
        assert_eq!(open(None), "Alice invited you to play Tile Lite Elite");
    }

    /// INV-8: a link that can no longer be answered names who sent it and why,
    /// and one the visitor accepted leads to its game.
    #[test]
    fn a_link_that_cannot_be_answered_says_why_and_never_who() {
        let inviter = String::from("Alice");
        let unavailable = |why: &str| Destination::Page(Found::Unavailable(why.into()));
        for (preview, leads_to) in [
            (
                InvitationPreviewDto::Spent {
                    inviter: inviter.clone(),
                },
                unavailable(
                    "This invitation from Alice is no longer available: it has been used or \
                     withdrawn.",
                ),
            ),
            (
                InvitationPreviewDto::Aborted {
                    inviter: inviter.clone(),
                },
                unavailable("Alice's game has been called off."),
            ),
            (
                InvitationPreviewDto::Started { inviter },
                unavailable("Alice's game has already started."),
            ),
            (
                InvitationPreviewDto::Yours {
                    game_id: "g".into(),
                    seat: 2,
                },
                Destination::Game(GameId("g".into())),
            ),
        ] {
            assert_eq!(Destination::from(preview), leads_to);
        }
    }
}
