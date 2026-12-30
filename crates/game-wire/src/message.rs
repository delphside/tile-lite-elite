//! What a client may ask of a game.

use rules_shared::{MoveCandidate, Tile};

use crate::{PlayerId, SeatId};

/// A client's message to one game (71-03, *One version, moved in one
/// place*). Who sends it is not in the message: the link knows, a signed-in
/// session or a listed bot's identity, so it cannot be forged by filling in a
/// field. A seat in play is named by its turn-order number, since one account
/// may hold several; a seat before the start by its id, since the start
/// renumbers seats. The server's own messages are its `SystemMessage`, which
/// no client can build. Undo and redo join with #272.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameMessage {
    Place {
        seat: u8,
        candidate: MoveCandidate,
    },
    Pass {
        seat: u8,
    },
    Exchange {
        seat: u8,
        tiles: Vec<Tile>,
    },
    Resign {
        seat: u8,
    },
    /// The creator's only (GAME-6).
    ForceResign {
        seat: u8,
    },
    /// Ends a game in play. The creator's only (GAME-1).
    Abort,
    /// Ends a game that has not started and takes it off its creator's list,
    /// in one change. The creator's only.
    CallOff,
    /// Another edition for a game that has not started, by its registry name.
    /// The creator's only.
    EditionChanged {
        variant: String,
    },
    /// Another time per move for a game that has not started. The creator's
    /// only.
    MoveTimeLimitChanged {
        move_time_limit_seconds: u64,
    },
    /// An invited seat's invitation is sent with it.
    SeatAdded {
        seat: NewSeat,
    },
    InvitationAccepted {
        seat: SeatId,
    },
    InvitationDeclined {
        seat: SeatId,
    },
    SeatWithdrawn {
        seat: SeatId,
    },
    KeepRequested,
    /// Deals the racks and drops the spent seats, in one step.
    Start,
    SeatsSwapped {
        a: SeatId,
        b: SeatId,
    },
    ChatPosted {
        body: String,
    },
    /// `None`: a creator who holds no seat.
    Hide {
        seat: Option<SeatId>,
    },
}

/// The kind of seat a creator adds (71-04, *How a seat is filled*).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewSeat {
    /// The creator's own: claimed on the spot.
    Own,
    /// A listed bot: claimed on the spot.
    Bot {
        player: PlayerId,
    },
    /// Resolved to a player when the seat is added; naming the creator adds
    /// the creator's own seat (#106).
    ByName {
        display_name: String,
    },
    ByEmail {
        email: String,
    },
    Open,
}
