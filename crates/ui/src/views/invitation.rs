//! The page behind an invitation's link, `/invite?id=…` (71-04).

use api::game::InvitationPreviewDto;
use dioxus::prelude::*;
use game_wire::{GameId, GameView, PlayerId, SeatId};

use crate::app::{Failure, invite_id_from_url, sleep_ms, strip_invite_from_url};
use crate::client::{Client, Link, LinkAnswer, use_held};
use crate::edition_label::edition_label;
use crate::seats::{Standing, seats_of};

/// What a link is to the visitor following it.
#[derive(Debug, Clone, PartialEq)]
enum Found {
    /// An invitation they may answer.
    Offer(Offer),
    /// They have answered it already, and hold the seat.
    Held(GameId),
    /// Why the seat behind it cannot be had. Never who has it (INV-8).
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq)]
struct Offer {
    inviter: String,
    variant: String,
    seats_filled: usize,
    seats_total: usize,
    /// The seat, once the link is associated with the visitor.
    yours: Option<(GameId, SeatId)>,
}

impl Offer {
    fn invites_you(&self) -> String {
        format!("{} invited you to play Tile Lite Elite", self.inviter)
    }
}

impl Found {
    /// An invitation that is the visitor's own, as its game has it: the
    /// preview does not say whether they have accepted it.
    fn yours(view: &GameView, seat: SeatId, viewer: Option<&PlayerId>) -> Self {
        let seats = seats_of(view);
        if seats
            .iter()
            .any(|held| held.id == seat && held.is_held_by(viewer))
        {
            return Self::Held(view.game_id.clone());
        }
        let staying = seats.iter().filter(|seat| seat.standing != Standing::Spent);
        Self::Offer(Offer {
            inviter: view
                .player(&view.creator)
                .map_or_else(String::new, |creator| creator.display_name.clone()),
            variant: view.variant.name().to_string(),
            seats_filled: staying.clone().filter(|seat| seat.is_held()).count(),
            seats_total: staying.count(),
            yours: Some((view.game_id.clone(), seat)),
        })
    }
}

/// The invitation whose link opened the app, until it is answered or put away.
#[derive(Clone, Copy, PartialEq)]
pub struct Invitation {
    id: Signal<Option<String>>,
    found: Signal<Option<Result<Found, String>>>,
    /// The seat, once this page has claimed the link for the visitor.
    claimed: Signal<Option<(GameId, SeatId)>>,
}

/// Reads the link's invitation, and again when somebody signs in: the server
/// tells only a signed-in visitor that the seat is already theirs. While the
/// server is away or busy it is asked again.
pub fn use_invitation(client: Client) -> Invitation {
    let id = use_held(invite_id_from_url);
    let mut found = use_held(|| None);
    let mut claimed = use_held(|| None);
    let token = use_memo(move || client.token());
    use_effect(move || {
        let (Some(link), token) = (id(), token()) else {
            return;
        };
        // Whoever claimed it here may not be who is signed in now.
        claimed.set(None);
        found.set(None);
        spawn(async move {
            loop {
                let answer = find(client, &link).await;
                // What it is to somebody who has since signed in or out is not
                // what it is to whoever is here now.
                if client.token_now() != token || id.peek().as_ref() != Some(&link) {
                    return;
                }
                let retry_ms = answer.as_ref().err().and_then(Failure::retry_ms);
                found.set(Some(answer.map_err(|failure| failure.sentence())));
                let Some(retry_ms) = retry_ms else { return };
                sleep_ms(retry_ms).await;
            }
        });
    });
    Invitation { id, found, claimed }
}

async fn find(client: Client, invitation: &str) -> Result<Found, Failure> {
    let unavailable = |why| Ok(Found::Unavailable(why));
    match client.preview(invitation).await? {
        InvitationPreviewDto::Open {
            inviter,
            variant,
            seats_filled,
            seats_total,
            ..
        } => Ok(Found::Offer(Offer {
            inviter,
            variant,
            seats_filled: usize::from(seats_filled),
            seats_total: usize::from(seats_total),
            yours: None,
        })),
        InvitationPreviewDto::Yours { game_id, seat } => {
            let view = client.read_game(&GameId(game_id)).await?;
            Ok(Found::yours(&view, SeatId(seat), client.viewer().as_ref()))
        }
        InvitationPreviewDto::Spent { inviter } => unavailable(format!(
            "This invitation from {inviter} is no longer available: it has been used or withdrawn."
        )),
        InvitationPreviewDto::Aborted { inviter } => {
            unavailable(format!("{inviter}'s game has been called off."))
        }
        InvitationPreviewDto::Started { inviter } => {
            unavailable(format!("{inviter}'s game has already started."))
        }
    }
}

impl Invitation {
    /// What the sign-in form says of it to a visitor who has not signed in.
    pub fn notice(&self) -> Option<String> {
        self.id.read().as_ref()?;
        match self.found.read().as_ref()? {
            Ok(Found::Offer(offer)) => Some(format!(
                "{} — log in or register below to accept.",
                offer.invites_you()
            )),
            Ok(Found::Unavailable(why)) => Some(format!(
                "{why} Log in or register to start a game of your own."
            )),
            // Only somebody signed in holds a seat.
            Ok(Found::Held(_)) => None,
            Err(error) => Some(error.clone()),
        }
    }

    fn put_away(mut self) {
        self.id.set(None);
        self.found.set(None);
        strip_invite_from_url();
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
    let is_loading = client.is_loading();
    let body = match (invitation.found)() {
        None => rsx! {
            p { class: "modal-copy", "Loading invitation..." }
        },
        Some(Err(why)) | Some(Ok(Found::Unavailable(why))) => rsx! {
            h2 { class: "modal-title", "Game invitation" }
            p { class: "modal-copy", "{why}" }
            div { class: "modal-actions",
                button {
                    class: "toggle-button",
                    onclick: move |_| invitation.put_away(),
                    "Dismiss"
                }
            }
        },
        Some(Ok(Found::Held(game))) => rsx! {
            h2 { class: "modal-title", "Game invitation" }
            p { class: "modal-copy", "You have already accepted this invitation." }
            div { class: "modal-actions",
                button {
                    class: "toggle-button",
                    onclick: move |_| {
                        client.select(game.clone());
                        invitation.put_away();
                    },
                    "Open the game"
                }
            }
        },
        Some(Ok(Found::Offer(offer))) => {
            let link = match (invitation.claimed)().or_else(|| offer.yours.clone()) {
                Some((game, seat)) => Link::Claimed(game, seat),
                None => Link::Unclaimed(id),
            };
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
                p { class: "modal-copy", "{offer.invites_you()}." }
                p { class: "modal-copy",
                    "{edition_label(&offer.variant)}, {offer.seats_filled} of {offer.seats_total} seats taken."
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
    };
    rsx! {
        div { class: "modal-backdrop",
            div { class: "auth-panel modal-card", {body} }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_views::*;
    use game_wire::{GameStatus, Invitation as Invited, PlayerRef, SeatState, SeatView};

    /// Alice's game: her seat, one emailed to Bob in this state, and one
    /// declined.
    fn waiting(state: SeatState) -> GameView {
        let seat = |id, number, player, state| SeatView {
            id: SeatId(id),
            number,
            player,
            state,
        };
        let holder = (state == SeatState::Claimed).then(|| player("bob"));
        GameView {
            status: GameStatus::Waiting,
            creator: player(ALICE),
            players: vec![PlayerRef {
                id: player(ALICE),
                display_name: "Alice".into(),
                current_rating: None,
            }],
            seats: vec![
                seat(1, 0, Some(player(ALICE)), SeatState::Claimed),
                seat(2, 1, holder, state),
                seat(3, 2, None, SeatState::Declined),
            ],
            ..view("g", 1)
        }
    }

    /// INV-8: followed by the account it is associated with, a link opens the
    /// invitation, or the game once that has been accepted.
    #[test]
    fn a_link_of_ones_own_offers_the_seat_until_it_is_held() {
        let emailed = SeatState::Invited(Invited::Email {
            addressee: Some(player("bob")),
            address: None,
        });
        let bob = player("bob");
        assert_eq!(
            Found::yours(&waiting(emailed), SeatId(2), Some(&bob)),
            Found::Offer(Offer {
                inviter: "Alice".into(),
                variant: view("g", 1).variant.name().to_string(),
                seats_filled: 1,
                seats_total: 2,
                yours: Some((GameId("g".into()), SeatId(2))),
            })
        );
        assert_eq!(
            Found::yours(&waiting(SeatState::Claimed), SeatId(2), Some(&bob)),
            Found::Held(GameId("g".into()))
        );
    }
}
