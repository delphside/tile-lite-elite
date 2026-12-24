//! **The seat** (71-04, *The seat*): one place at a game, and where it has got
//! to.
//!
//! A seat's state is one value of an enum that carries what that state has: a
//! claimed seat has no rack and no score, a departed one no rack. Every other
//! field is true of every seat in every state. The fields are public so a
//! reader can match on them; only `GameSession`, which holds the seats
//! privately, can change one.
//!
//! **Where this is still the old seat.** `kind`, `display_name` and `engine_id`
//! are copies the old routes and DTOs still read. A bot's account (#268's
//! database rebuild) replaces `kind` and `engine_id`, and the lookup the new
//! read shape does replaces `display_name` (#268's switch of reads to the new
//! DTOs).

use api::SeatKind;
use game_wire::{Departure, PlayerId, SeatId};
use rules_shared::Rack;

/// The ID an invitation carries in the link and in its `game_invitations` row,
/// fixed when its seat is added.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InvitationId(pub String);

impl InvitationId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

/// The ID a legacy seat's invitation carries when a snapshot written before
/// invitations were sent with their seat is loaded: nothing was sent for it, so
/// there is no row, no link and nobody to tell. It is derived from the game and
/// the seat so that loading the same snapshot twice gives the same game.
/// **It is never an ID a row or a link carries**, and goes with the snapshots
/// when the database is rebuilt (#268).
pub fn unsent_invitation_id(game_id: &str, seat: SeatId) -> InvitationId {
    InvitationId(format!("{game_id}-seat-{}", seat.0))
}

impl Default for InvitationId {
    fn default() -> Self {
        Self::new()
    }
}

/// How a seat is to be filled, fixed when the seat is added. `None` on the
/// seat for the creator's own and for a bot's, which are filled on the spot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invitation {
    ByName { player: PlayerId },
    ByEmail { email: String },
    Open,
}

/// Where a seat has got to (71-04, *The model*). The player is on the
/// [`Seat`], not in each state, so one fact has one home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeatState {
    /// Pending: it might still be filled. `addressee` is the account a seat
    /// by name is for; a seat by email or open to anybody has `None`, until
    /// #439 names an emailed seat's from a verified address.
    Invited {
        id: InvitationId,
        addressee: Option<PlayerId>,
    },
    Claimed,
    /// Terminal: spent until the start drops it.
    Declined,
    /// Terminal: spent until the start drops it.
    Withdrawn,
    Playing {
        rack: Rack,
        score: i32,
    },
    Departed {
        score: i32,
        how: Departure,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    /// A per-game counter, one more than the highest in the game, set when the
    /// seat is added and stored with it. Never reused, unchanged by the start.
    pub id: SeatId,
    /// The turn order. Before the start it is the seat's place in the roster,
    /// spent seats included; the start drops the spent seats and renumbers the
    /// rest, and after it the numbers are fixed.
    pub number: u8,
    /// Set when it is known: at creation for the creator's seat, a bot's or a
    /// named seat, otherwise when the seat is claimed; kept by a seat that is
    /// declined or withdrawn, which names whoever said no or walked away. A
    /// bot's seat holds its bot's account.
    pub player: Option<PlayerId>,
    /// Fixed at creation; `None` for the creator's own seat and a bot's.
    pub invitation: Option<Invitation>,
    pub state: SeatState,
    /// This seat's player has hidden the game from their own list. A flag on
    /// the seat, not the game: nobody else's view changes.
    pub hidden_by_player: bool,
    /// The `turn` a "your time is running low" email was last sent for on this
    /// seat. A seat is on turn at one value of `turn` only: its turn ends with
    /// its own move, which moves `turn`, or its departure, after which it is
    /// never on turn. So equality with the game's `turn` means *a reminder was
    /// sent for this seat's current turn*, though a departure may hand the turn
    /// to another seat without moving `turn`.
    pub reminder_sent_turn: Option<i64>,
    /// Transitional (see the module comment).
    pub kind: SeatKind,
    pub display_name: String,
    pub engine_id: Option<String>,
}

impl Seat {
    /// A seat filled on the spot: the creator's own, or an engine's. The
    /// session numbers it when the game is built or the seat added.
    pub fn claimed(
        player: Option<PlayerId>,
        display_name: String,
        kind: SeatKind,
        engine_id: Option<String>,
    ) -> Self {
        Self::blank(
            player,
            None,
            SeatState::Claimed,
            display_name,
            kind,
            engine_id,
        )
    }

    /// A seat that is to be filled by invitation. A named seat knows its
    /// player from the start and is addressed to them.
    pub fn invited(invitation: Invitation, display_name: String) -> Self {
        let (player, addressee) = match &invitation {
            Invitation::ByName { player } => (Some(player.clone()), Some(player.clone())),
            Invitation::ByEmail { .. } | Invitation::Open => (None, None),
        };
        Self::blank(
            player,
            Some(invitation),
            SeatState::Invited {
                id: InvitationId::new(),
                addressee,
            },
            display_name,
            SeatKind::Human,
            None,
        )
    }

    fn blank(
        player: Option<PlayerId>,
        invitation: Option<Invitation>,
        state: SeatState,
        display_name: String,
        kind: SeatKind,
        engine_id: Option<String>,
    ) -> Self {
        Self {
            id: SeatId(0),
            number: 0,
            player,
            invitation,
            state,
            hidden_by_player: false,
            reminder_sent_turn: None,
            kind,
            display_name,
            engine_id,
        }
    }

    /// The account that holds this seat: only while it is claimed, playing or
    /// departed. A seat that is invited, declined or withdrawn is held by
    /// nobody, whoever it names.
    pub fn holder(&self) -> Option<&str> {
        match self.state {
            SeatState::Claimed | SeatState::Playing { .. } | SeatState::Departed { .. } => {
                self.player.as_ref().map(|player| player.0.as_str())
            }
            SeatState::Invited { .. } | SeatState::Declined | SeatState::Withdrawn => None,
        }
    }

    /// Declined or withdrawn: terminal, and dropped by the start.
    pub fn is_spent(&self) -> bool {
        matches!(self.state, SeatState::Declined | SeatState::Withdrawn)
    }

    /// Invited: it might still be filled.
    pub fn is_pending(&self) -> bool {
        matches!(self.state, SeatState::Invited { .. })
    }

    pub fn is_playing(&self) -> bool {
        matches!(self.state, SeatState::Playing { .. })
    }

    /// Left the game in play, however.
    pub fn has_left(&self) -> bool {
        matches!(self.state, SeatState::Departed { .. })
    }

    /// The seat's score: what it holds while playing or after it left, and
    /// nothing before the deal.
    pub fn score(&self) -> i32 {
        match self.state {
            SeatState::Playing { score, .. } | SeatState::Departed { score, .. } => score,
            _ => 0,
        }
    }

    /// The tiles it holds: none unless it is playing.
    pub fn rack(&self) -> Rack {
        match self.state {
            SeatState::Playing { rack, .. } => rack,
            _ => Rack::default(),
        }
    }

    /// The address a seat by email was invited at.
    pub fn invited_email(&self) -> Option<&str> {
        match &self.invitation {
            Some(Invitation::ByEmail { email }) => Some(email),
            _ => None,
        }
    }

    /// How an `Invited` seat is to be filled, as `viewer` may see it
    /// (71-04, *Who may accept*; INV-6): a seat by name shows its player to
    /// everybody, a seat by email its addressee to that player alone and the
    /// address the creator typed to the creator alone, and an open seat shows
    /// neither. **Never the invitation's ID**: whoever has it may answer an
    /// emailed invitation by its link, and the view type has no place for
    /// it. `None` for a seat that is not `Invited`.
    pub fn invitation_seen_by(
        &self,
        viewer: Option<&PlayerId>,
        viewer_is_creator: bool,
    ) -> Option<game_wire::Invitation> {
        let SeatState::Invited { addressee, .. } = &self.state else {
            return None;
        };
        Some(match self.invitation.as_ref()? {
            Invitation::ByName { player } => game_wire::Invitation::ByName {
                addressee: player.clone(),
            },
            Invitation::ByEmail { email } => game_wire::Invitation::Email {
                addressee: addressee
                    .clone()
                    .filter(|addressee| viewer == Some(addressee)),
                address: viewer_is_creator.then(|| email.clone()),
            },
            Invitation::Open => game_wire::Invitation::Open,
        })
    }

    /// The invitation ID, while the seat is waiting on one.
    pub fn pending_invitation(&self) -> Option<&InvitationId> {
        match &self.state {
            SeatState::Invited { id, .. } => Some(id),
            _ => None,
        }
    }

    /// A rack set to a position a test needs.
    #[cfg(test)]
    pub(crate) fn set_rack(&mut self, new_rack: Rack) {
        match &mut self.state {
            SeatState::Playing { rack, .. } => *rack = new_rack,
            other => panic!("a rack is set on a playing seat, not {other:?}"),
        }
    }

    /// A score set to a position a test needs.
    #[cfg(test)]
    pub(crate) fn set_score(&mut self, new_score: i32) {
        match &mut self.state {
            SeatState::Playing { score, .. } | SeatState::Departed { score, .. } => {
                *score = new_score
            }
            other => panic!("a score is set on a playing seat, not {other:?}"),
        }
    }

    /// A seat that has left, as a test needs it.
    #[cfg(test)]
    pub(crate) fn set_departed(&mut self, how: Departure) {
        let score = self.score();
        self.state = SeatState::Departed { score, how };
    }
}
