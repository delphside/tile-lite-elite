//! `game-wire`: the interface layer of #71 (71-05, *The interface layer*).
//!
//! What every client and the server share: the game as one viewer may see
//! it ([`GameView`]), the two message enums ([`GameMessage`] in, and
//! [`GameUpdate`] out), the client core ([`GameLink`]), the bot that sits on
//! it ([`Bot`], with the `bot` feature) and the conversions to and from the
//! DTOs in `api::game`. It never sees the server's `GameSession`: the server
//! builds each `GameView`, and this crate only converts it.
//!
//! `api` and `rules-shared` know nothing of this crate, which depends on
//! both, and, with the `bot` feature, on `engine-core` for the engine a bot
//! plays with.

#![allow(async_fn_in_trait)] // `GameLink` is used only with generics, never `dyn`

mod convert;
mod link;
mod message;
mod view;

#[cfg(feature = "bot")]
mod bot;

pub use convert::{
    WireError, accepted_from_dto, accepted_to_dto, board_from_dto, board_to_dto, game_from_dto,
    game_to_dto, message_from_dto, message_to_dto, move_candidate_from_dto, move_candidate_to_dto,
    rack_from_dto, rack_to_dto, seat_refs_from_dto, seat_refs_to_dto, tile_from_dto, tile_to_dto,
    update_from_dto, update_to_dto,
};
pub use link::{Accepted, GameLink, LinkError, SubmitError};
pub use message::{GameMessage, NewSeat};
pub use view::{
    ChatContent, ChatMessage, Departure, FinalBonus, GameId, GameStatus, GameUpdate, GameView,
    Invitation, MoveKind, MoveRecord, PlayerId, PlayerRef, SeatId, SeatRack, SeatRef, SeatState,
    SeatView, Variant,
};

#[cfg(feature = "bot")]
pub use bot::{Bot, NoTurn, SearchLimit, Turn, take_turn};

/// The structured event a change produced, safe for any recipient: seat ids
/// or numbers, player ids, words and scores, nothing hidden from any player.
/// The server keeps its own `GameEvent` and converts it to this once, when it
/// publishes.
pub use api::game::{ChangeCategory, GameEndDto, GameEventDto, RackAdjustmentDto};

/// The error body every refusal carries (#402's), and its reason.
pub use api::game::{ErrorDto, InfoReason, Reason};

#[cfg(feature = "bot")]
pub use engine_core::{EnginePlayer, GameEngine, Level, LevelError};
