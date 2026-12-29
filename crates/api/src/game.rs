//! The game's wire contract under #71 (delphside/tile-lite-elite#268): what
//! crosses HTTP and the WebSocket for one game. `crates/game-wire` converts
//! these to and from the objects every client and the server share, so no
//! client reads a DTO directly.
//!
//! Added beside the top-level DTOs that the as-is server and client still
//! use, and the only home of the game's DTOs once WP A has moved both across
//! (expand, then contract). The DTOs that do not change are re-exported here,
//! so this module is the whole of the game's contract.
//!
//! The shapes are 71-05b's (*The wire types*); the message's route is
//! `POST /games/{game_id}/messages`, answered 200 with [`AcceptedDto`], the
//! resulting state; a 4xx with its [`ErrorDto`]; or 503 with `Retry-After`.
//! The same state reaches every viewer on `/games/{game_id}/events`, and a
//! client keeps whichever of the two has the higher version.

use serde::{Deserialize, Serialize};

pub use crate::{
    ApiError as ErrorDto, BoardCellDto, DirectionDto, GameStatus, MoveCandidateDto, PositionDto,
    PremiumDto, RackDto, Reason, TileDto, TilePlacementDto,
};

// ----- inbound: client to server ----------------------------------------

/// The body of `POST /games/{game_id}/messages`: one variant per
/// `GameMessage` (71-03, *One version, moved in one place*). Who sends it is
/// the session's account, never a field. A seat in play is named by its
/// turn-order `number`; a seat before the start by its `id`, which the start
/// does not change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GameMessageDto {
    Place {
        seat: u8,
        candidate: MoveCandidateDto,
    },
    Pass {
        seat: u8,
    },
    Exchange {
        seat: u8,
        tiles: Vec<TileDto>,
    },
    Resign {
        seat: u8,
    },
    ForceResign {
        seat: u8,
    },
    /// Ends a game in play.
    Abort,
    /// Ends a game that has not started and takes it off its creator's list.
    CallOff,
    /// Before the start: another edition, by its registry name.
    EditionChanged {
        variant: String,
    },
    /// Before the start: another time per move.
    MoveTimeLimitChanged {
        move_time_limit_seconds: u64,
    },
    SeatAdded {
        seat: NewSeatDto,
    },
    InvitationAccepted {
        seat: u32,
    },
    InvitationDeclined {
        seat: u32,
    },
    SeatWithdrawn {
        seat: u32,
    },
    KeepRequested,
    Start,
    SeatsSwapped {
        a: u32,
        b: u32,
    },
    ChatPosted {
        body: String,
    },
    /// Takes the game off the sender's list. `Some`: their own seat, once
    /// they are no longer playing in it. `None`: the game itself, the
    /// creator's once it is over. A creator's `Some(own)` once it is over
    /// takes the game off their list as `None` does, and also hides the seat;
    /// before then it hides only the seat.
    Hide {
        seat: Option<u32>,
    },
}

/// What a creator asks for when adding a seat: one of the five kinds
/// (71-04, *How a seat is filled*). An invited seat's invitation is sent with
/// it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewSeatDto {
    /// The creator's own seat.
    Own,
    /// A listed bot, by its account.
    Bot {
        player_id: String,
    },
    /// A player, by display name, resolved when the seat is added.
    ByName {
        display_name: String,
    },
    ByEmail {
        email: String,
    },
    Open,
}

/// The answer to an accepted message: the state it produced, so the sender
/// knows the change landed (71-03, *Closed by the client waiting*). `reason`
/// informs the caller of something about a success, as for a keep after the
/// start.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AcceptedDto {
    pub game: GameStateDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<InfoReason>,
}

/// The answer to accepting an invitation by its link
/// (`POST /invitations/{invitation_id}/accept`): the game, and the id of the
/// seat taken, since an account may hold several.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InvitationAcceptedDto {
    pub game: GameStateDto,
    pub seat: u32,
}

/// A reason that informs on a success, its `outcome` `ok`. It is no error,
/// so it has no error type, status or blip and is not a [`Reason`]
/// (docs/1.10, *The severity of an error*). Stable and never reused, as a
/// `Reason` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum InfoReason {
    /// A keep or a second start sent after the start: the game had already
    /// started, so the message did nothing.
    GameAlreadyStarted,
    /// A reason a newer server sends, which this build does not know. The
    /// server never sends it.
    #[serde(other)]
    Unknown,
}

// ----- invitations: the link's page and the open seats ----------------------

/// What the page behind an invitation's link shows
/// (`GET /invitations/{invitation_id}/preview`), tagged by `kind`. The link is
/// a bearer credential and the page is public, so it holds only what the
/// visitor needs to decide how to answer it: never who took a seat
/// (INV-8), and the game's own ID only to the seat's holder or addressee and
/// while the seat can still be had. `inviter` is the creator's display name, as
/// the old preview gave.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InvitationPreviewDto {
    /// The seat can be had: an emailed seat still unanswered and addressed to
    /// nobody, or a seat open to anybody.
    Open {
        inviter: String,
        /// The address the link was sent to, for an emailed seat; `None` for
        /// an open one. Whoever holds a link that can still be answered may see
        /// it (INV-6), so no other kind carries it, and it is never logged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invited_email: Option<String>,
        game_id: String,
        variant: String,
        seats_filled: u8,
        seats_total: u8,
    },
    /// The visitor is signed in as the seat's holder, whatever the game's
    /// status, or as its addressee while the game is waiting.
    Yours { game_id: String, seat: u32 },
    /// The seat has another addressee, is held by another account, or is
    /// spent.
    Spent { inviter: String },
    /// The game was called off or aborted, and the visitor holds no seat by this link.
    Aborted { inviter: String },
    /// The game has started, and the visitor holds no seat by this link.
    Started { inviter: String },
}

/// One seat anybody may take (`GET /open-seats`, GAME-10): `Invited` with an
/// `Open` invitation, in a game that is still `Waiting`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenSeatDto {
    pub game_id: String,
    /// The seat's id, which `InvitationAccepted { seat }` names.
    pub seat: u32,
    pub creator: PlayerRefDto,
    pub variant: String,
    /// Seats held, of the seats the start will keep: the spent ones drop.
    pub seats_filled: u8,
    pub seats_total: u8,
    /// Seconds since the Unix epoch.
    pub created_at: i64,
}

// ----- the seat -----------------------------------------------------------

/// One seat as its viewer may see it (71-05b, *The seat, on the wire*).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeatDto {
    /// The seat's id, fixed for the life of the game.
    pub id: u32,
    /// The turn order; the start renumbers it.
    pub number: u8,
    pub player_id: Option<String>,
    pub state: SeatStateDto,
    /// Present only for `Playing`.
    pub rack: Option<SeatRackDto>,
    /// Present only for `Playing` and `Departed`.
    pub score: Option<i32>,
}

/// Where a seat has got to: `SeatState`, tagged. The rack and score are the
/// seat's own fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SeatStateDto {
    /// Pending. The invitation's id is never here: whoever has it may answer
    /// an emailed invitation by its link.
    Invited {
        invitation: InvitationDto,
    },
    Claimed,
    /// `address`: the email the creator typed, for a seat by email, shown to
    /// the creator alone (INV-6). A link's decline names nobody, so it is what
    /// says who was asked.
    Declined {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        address: Option<String>,
    },
    Withdrawn,
    Playing,
    Departed {
        how: DepartureDto,
    },
}

/// How an invited seat is to be filled, fixed when the seat is added, as one
/// viewer may see it: the server's `view_for` leaves out what the viewer may
/// not see, and no kind can carry what it never shows (DA ruling,
/// 2026-12-13).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InvitationDto {
    /// A player by display name, shown to everybody.
    ByName { addressee_id: String },
    /// An email: the addressee once resolved, shown to the addressee alone
    /// (INV-6); the typed address, shown to the creator alone.
    Email {
        addressee_id: Option<String>,
        address: Option<String>,
    },
    /// Any signed-in player: no addressee and no address.
    Open,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DepartureDto {
    Resigned,
    ForceResigned,
    TimedOut,
}

/// A rack: its tiles for the viewer's own seat, only its size for another's.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SeatRackDto {
    Visible { tiles: RackDto },
    Hidden { count: u8 },
}

// ----- the game -----------------------------------------------------------

/// The game as one viewer may see it (71-05b, *The game, on the wire*).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameStateDto {
    pub id: String,
    pub version: i64,
    /// The turn counter, shown to the player; separate from `version`.
    pub turn: i64,
    pub status: GameStatus,
    pub creator_player_id: String,
    pub variant: String,
    pub language: String,
    pub board_layout: String,
    pub current_seat: u8,
    pub winner_seat: Option<u8>,
    /// Set only when the game ended because someone went out: the seat that
    /// received the end-of-game rack bonus, and how many points it was. Both
    /// or neither.
    pub final_bonus_seat: Option<u8>,
    pub final_bonus_points: Option<i32>,
    pub bag_count: u16,
    pub move_time_limit_seconds: u64,
    /// Seconds since the Unix epoch when `current_seat`'s turn began.
    /// Meaningless while `status` is not `Active`.
    pub turn_started_at: i64,
    pub seats: Vec<SeatDto>,
    pub board: Vec<BoardCellDto>,
    pub moves: Vec<MoveRecordDto>,
    /// Only the chat this viewer may read.
    pub messages: Vec<ChatMessageDto>,
    /// Every player the game mentions, resolved when the DTO is built, so a
    /// rename arrives without anything being copied into the game.
    pub players: Vec<PlayerRefDto>,
}

/// Everything about a person that a game refers to but does not own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlayerRefDto {
    pub id: String,
    pub display_name: String,
    pub current_rating: Option<f64>,
}

/// One record of the move history. Every change to a score is one, the
/// end-of-game rack adjustments included (71-05b, *Every score change is a
/// move record*).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MoveRecordDto {
    pub move_number: i64,
    pub seat_number: u8,
    pub move_type: MoveTypeDto,
    pub main_word: Option<String>,
    pub score_delta: i32,
    /// The squares a placement put a tile on; empty for anything else.
    pub positions: Vec<PositionDto>,
    /// How long the move took, in microseconds, where it was measured.
    pub elapsed_us: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MoveTypeDto {
    Place,
    Pass,
    Exchange,
    Resign,
    ForceResign,
    Timeout,
    /// Not a turn: an end-of-game rack adjustment.
    RackAdjustment,
}

/// One entry of a game's chat, in `GameStateDto.messages`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessageDto {
    pub id: String,
    pub created_at: i64,
    #[serde(flatten)]
    pub content: ChatContentDto,
}

/// What an entry says. One from the game itself names no player and carries the
/// new value, which the client puts into words (GAME-12, GAME-19).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatContentDto {
    /// A player's message.
    Posted {
        player_id: String,
        body: String,
    },
    EditionChanged {
        variant: String,
    },
    MoveTimeLimitChanged {
        move_time_limit_seconds: u64,
    },
    /// An entry a newer server sends, which this build does not know and does
    /// not show. The server never sends it.
    #[serde(other)]
    Unknown,
}

// ----- the list ---------------------------------------------------------------

/// Why a game is in a caller's `GET /games` list. One flat, tagged list, so a
/// client groups, sorts and filters as it likes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GameRelationship {
    /// You hold a seat in a game in play, and it is on turn.
    YourTurn,
    /// A participant (GAME-15) whose seat is not on turn, and who has not
    /// hidden the game. A seat declined or withdrawn is hidden by that change,
    /// so it is not here.
    Participant,
    /// You created the game and hold no unhidden seat in it. The creator
    /// keeps the game in their list, whatever they do with their own seat,
    /// until the game is over and they hide it, which hides their own seats
    /// too.
    Creator,
    /// A seat in the game is `Invited` with you as its addressee.
    Invited,
}

/// One game in the caller's list (`GET /games`): the game without its board,
/// racks, moves and chat, which `GET /games/{game_id}` gives once the game is
/// chosen. Its seats and players are the caller's own view of them
/// (`SeatDto::rack` is always `None` here), so what the caller may not see is
/// left out of the list as it is out of the game.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameSummaryDto {
    pub id: String,
    pub status: GameStatus,
    pub variant: String,
    /// The turn-order number of the seat on turn.
    pub current_seat: u8,
    pub seats: Vec<SeatDto>,
    /// Every player the seats mention, as in `GameStateDto::players`.
    pub players: Vec<PlayerRefDto>,
    /// Seconds since the Unix epoch of the game's latest move or other
    /// change, or its creation.
    pub last_activity_at: i64,
    pub move_time_limit_seconds: u64,
    /// Meaningless while `status` is not `Active`.
    pub turn_started_at: i64,
    pub relationship: GameRelationship,
    /// Set when `relationship` is `Invited`: the id of the seat the caller was
    /// invited to, which `InvitationAccepted { seat }` names.
    pub invitation_seat: Option<u32>,
    /// When the newest chat entry the caller received was made: another
    /// player's message, or one of the game's own to anybody but its creator,
    /// who caused it. A client compares this with its own watermark: the server
    /// keeps no read receipts.
    pub last_message_received_at: Option<i64>,
}

// ----- events ---------------------------------------------------------------

/// What happened, structured, so a client renders it in its own language
/// (71-05b, *Structured descriptions*). An event that may come before the
/// start names a seat by its id (`u32`); an event of play by its number
/// (`u8`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GameEventDto {
    Placed {
        seat: u8,
        main_word: String,
        score: i32,
        ended: Option<GameEndDto>,
    },
    Passed {
        seat: u8,
        ended: Option<GameEndDto>,
    },
    Exchanged {
        seat: u8,
        count: u8,
        ended: Option<GameEndDto>,
    },
    Resigned {
        seat: u8,
    },
    ForceResigned {
        seat: u8,
    },
    TimedOut {
        seat: u8,
    },
    Created,
    InvitationAccepted {
        seat: u32,
    },
    InvitationDeclined {
        seat: u32,
    },
    SeatWithdrawn {
        seat: u32,
    },
    SeatAdded {
        seat: u32,
    },
    SeatsSwapped {
        a: u32,
        b: u32,
    },
    KeepRequested,
    /// `None`: a creator who holds no seat.
    SeatHidden {
        seat: Option<u32>,
    },
    ReminderSent {
        seat: u8,
    },
    Started,
    /// Aborted in play, or called off or force-ended before the start.
    Aborted,
    EditionChanged {
        variant: String,
    },
    MoveTimeLimitChanged {
        move_time_limit_seconds: u64,
    },
    UserDetailsUpdated {
        player: String,
    },
    ChatPosted {
        seat: Option<u32>,
        player: String,
    },
    /// An event a newer server sends, which this build does not know. The
    /// server never sends it.
    #[serde(other)]
    Unknown,
}

/// Which of the three categories a change belongs to. The client reads it
/// to decide what to redraw; nothing on the server branches on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeCategory {
    Board,
    Game,
    Periphery,
}

impl GameEventDto {
    pub fn category(&self) -> ChangeCategory {
        match self {
            Self::Placed { .. } => ChangeCategory::Board,
            Self::ChatPosted { .. } => ChangeCategory::Periphery,
            _ => ChangeCategory::Game,
        }
    }
}

/// The end a turn caused: going out, or reaching the scoreless limit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameEndDto {
    pub winner: Option<u8>,
    pub adjustments: Vec<RackAdjustmentDto>,
}

/// One seat's end-of-game rack adjustment, a move record of its own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RackAdjustmentDto {
    pub seat: u8,
    pub score_delta: i32,
}

// ----- the envelope ---------------------------------------------------------

/// One WebSocket frame: one variant per `GameUpdate` variant. A refused
/// message is the HTTP answer's error, so there is no frame for it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
// A frame is built, sent and dropped, never held in bulk, so the size of its
// largest variant costs nothing worth a box.
#[allow(clippy::large_enum_variant)]
pub enum ServerMessageDto {
    /// The whole state, for this recipient. Sent on connect, on reconnect
    /// and after every change. `because` is absent on the first and when
    /// states were skipped.
    State {
        game: GameStateDto,
        because: Option<GameEventDto>,
    },
    /// The account's full list of seats.
    Seats { seats: Vec<SeatRefDto> },
    /// The game no longer exists; nothing more follows for it.
    GameRemoved { game_id: String },
}

/// One seat of one game, by the seat's id.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct SeatRefDto {
    pub game_id: String,
    pub seat: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tags are the contract a third-party client reads, so they are
    /// pinned here rather than left to serde's defaults.
    #[test]
    fn the_message_and_the_frame_are_tagged_by_kind_in_snake_case() {
        let message = GameMessageDto::SeatsSwapped { a: 1, b: 3 };
        assert_eq!(
            serde_json::to_string(&message).unwrap(),
            r#"{"kind":"seats_swapped","a":1,"b":3}"#
        );
        let frame = ServerMessageDto::GameRemoved {
            game_id: "g1".into(),
        };
        assert_eq!(
            serde_json::to_string(&frame).unwrap(),
            r#"{"kind":"game_removed","game_id":"g1"}"#
        );
        let seat = NewSeatDto::ByEmail {
            email: "a@example.org".into(),
        };
        assert_eq!(
            serde_json::to_string(&seat).unwrap(),
            r#"{"kind":"by_email","email":"a@example.org"}"#
        );
    }

    fn kind_of<T: Serialize>(value: &T) -> String {
        serde_json::to_value(value).unwrap()["kind"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Checks each example's tag, that no two share one and that every
    /// variant has one.
    fn pin<T: Serialize>(examples: &[(T, &str)], variants: usize) {
        let mut seen = std::collections::BTreeSet::new();
        for (value, tag) in examples {
            assert_eq!(kind_of(value), *tag);
            assert!(seen.insert(*tag), "{tag} twice");
        }
        assert_eq!(seen.len(), variants, "a variant has no example");
    }

    /// Fails to compile when a variant is added, so it reaches the pins below.
    #[allow(dead_code)]
    fn every_variant_is_counted(
        m: &GameMessageDto,
        e: &GameEventDto,
        s: &SeatStateDto,
        (n, i, r, f): (&NewSeatDto, &InvitationDto, &SeatRackDto, &ServerMessageDto),
        (d, t, x, p): (
            &DepartureDto,
            &MoveTypeDto,
            &InfoReason,
            &InvitationPreviewDto,
        ),
    ) {
        match p {
            InvitationPreviewDto::Open { .. } | InvitationPreviewDto::Yours { .. } => {}
            InvitationPreviewDto::Spent { .. } | InvitationPreviewDto::Aborted { .. } => {}
            InvitationPreviewDto::Started { .. } => {}
        }
        match d {
            DepartureDto::Resigned | DepartureDto::ForceResigned | DepartureDto::TimedOut => {}
        }
        match t {
            MoveTypeDto::Place | MoveTypeDto::Pass | MoveTypeDto::Exchange => {}
            MoveTypeDto::Resign | MoveTypeDto::ForceResign | MoveTypeDto::Timeout => {}
            MoveTypeDto::RackAdjustment => {}
        }
        match x {
            InfoReason::GameAlreadyStarted | InfoReason::Unknown => {}
        }
        use GameEventDto as E;
        use GameMessageDto as M;
        match m {
            M::Place { .. } | M::Pass { .. } | M::Exchange { .. } | M::Resign { .. } => {}
            M::ForceResign { .. } | M::Abort | M::SeatAdded { .. } => {}
            M::CallOff | M::EditionChanged { .. } | M::MoveTimeLimitChanged { .. } => {}
            M::InvitationAccepted { .. } | M::InvitationDeclined { .. } => {}
            M::SeatWithdrawn { .. } | M::KeepRequested | M::Start => {}
            M::SeatsSwapped { .. } | M::ChatPosted { .. } | M::Hide { .. } => {}
        }
        match e {
            E::Placed { .. } | E::Passed { .. } | E::Exchanged { .. } | E::Resigned { .. } => {}
            E::ForceResigned { .. } | E::TimedOut { .. } | E::Created => {}
            E::InvitationAccepted { .. } | E::InvitationDeclined { .. } => {}
            E::SeatWithdrawn { .. } | E::SeatAdded { .. } => {}
            E::SeatsSwapped { .. } | E::KeepRequested | E::SeatHidden { .. } => {}
            E::ReminderSent { .. } | E::Started | E::Aborted => {}
            E::EditionChanged { .. } | E::MoveTimeLimitChanged { .. } => {}
            E::UserDetailsUpdated { .. } | E::ChatPosted { .. } | E::Unknown => {}
        }
        match s {
            SeatStateDto::Invited { .. } | SeatStateDto::Claimed => {}
            SeatStateDto::Declined { .. } => {}
            SeatStateDto::Withdrawn | SeatStateDto::Playing | SeatStateDto::Departed { .. } => {}
        }
        match n {
            NewSeatDto::Own | NewSeatDto::Bot { .. } | NewSeatDto::ByName { .. } => {}
            NewSeatDto::ByEmail { .. } | NewSeatDto::Open => {}
        }
        match i {
            InvitationDto::ByName { .. } | InvitationDto::Email { .. } | InvitationDto::Open => {}
        }
        match r {
            SeatRackDto::Visible { .. } | SeatRackDto::Hidden { .. } => {}
        }
        match f {
            ServerMessageDto::State { .. }
            | ServerMessageDto::Seats { .. }
            | ServerMessageDto::GameRemoved { .. } => {}
        }
    }

    /// Every tag a client reads, variant by variant, with the number of
    /// variants each enum has: `every_variant_is_counted` stops a new one
    /// compiling until it is listed there, and so here.
    #[test]
    fn every_variant_s_tag_is_pinned() {
        use GameMessageDto as M;
        let candidate = MoveCandidateDto {
            start: crate::PositionDto { x: 7, y: 7 },
            direction: crate::DirectionDto::Horizontal,
            tiles: vec![],
        };
        pin(
            &[
                (M::Place { seat: 0, candidate }, "place"),
                (M::Pass { seat: 0 }, "pass"),
                (
                    M::Exchange {
                        seat: 0,
                        tiles: vec![],
                    },
                    "exchange",
                ),
                (M::Resign { seat: 0 }, "resign"),
                (M::ForceResign { seat: 0 }, "force_resign"),
                (M::Abort, "abort"),
                (M::CallOff, "call_off"),
                (
                    M::EditionChanged {
                        variant: "german".into(),
                    },
                    "edition_changed",
                ),
                (
                    M::MoveTimeLimitChanged {
                        move_time_limit_seconds: 7200,
                    },
                    "move_time_limit_changed",
                ),
                (
                    M::SeatAdded {
                        seat: NewSeatDto::Open,
                    },
                    "seat_added",
                ),
                (M::InvitationAccepted { seat: 1 }, "invitation_accepted"),
                (M::InvitationDeclined { seat: 1 }, "invitation_declined"),
                (M::SeatWithdrawn { seat: 1 }, "seat_withdrawn"),
                (M::KeepRequested, "keep_requested"),
                (M::Start, "start"),
                (M::SeatsSwapped { a: 1, b: 2 }, "seats_swapped"),
                (M::ChatPosted { body: "hi".into() }, "chat_posted"),
                (M::Hide { seat: None }, "hide"),
            ],
            18,
        );
        pin(
            &[
                (NewSeatDto::Own, "own"),
                (
                    NewSeatDto::Bot {
                        player_id: "b".into(),
                    },
                    "bot",
                ),
                (
                    NewSeatDto::ByName {
                        display_name: "n".into(),
                    },
                    "by_name",
                ),
                (NewSeatDto::ByEmail { email: "e".into() }, "by_email"),
                (NewSeatDto::Open, "open"),
            ],
            5,
        );
        pin(
            &[
                (
                    SeatStateDto::Invited {
                        invitation: InvitationDto::Open,
                    },
                    "invited",
                ),
                (SeatStateDto::Claimed, "claimed"),
                (SeatStateDto::Declined { address: None }, "declined"),
                (SeatStateDto::Withdrawn, "withdrawn"),
                (SeatStateDto::Playing, "playing"),
                (
                    SeatStateDto::Departed {
                        how: DepartureDto::TimedOut,
                    },
                    "departed",
                ),
            ],
            6,
        );
        pin(
            &[
                (
                    InvitationPreviewDto::Open {
                        inviter: "i".into(),
                        invited_email: None,
                        game_id: "g".into(),
                        variant: "official".into(),
                        seats_filled: 1,
                        seats_total: 2,
                    },
                    "open",
                ),
                (
                    InvitationPreviewDto::Yours {
                        game_id: "g".into(),
                        seat: 1,
                    },
                    "yours",
                ),
                (
                    InvitationPreviewDto::Spent {
                        inviter: "i".into(),
                    },
                    "spent",
                ),
                (
                    InvitationPreviewDto::Aborted {
                        inviter: "i".into(),
                    },
                    "aborted",
                ),
                (
                    InvitationPreviewDto::Started {
                        inviter: "i".into(),
                    },
                    "started",
                ),
            ],
            5,
        );
        pin(
            &[
                (
                    SeatRackDto::Visible {
                        tiles: crate::RackDto {
                            counts: vec![],
                            blanks: 0,
                        },
                    },
                    "visible",
                ),
                (SeatRackDto::Hidden { count: 7 }, "hidden"),
            ],
            2,
        );
        use GameEventDto as E;
        pin(
            &[
                (
                    E::Placed {
                        seat: 0,
                        main_word: "CAT".into(),
                        score: 5,
                        ended: None,
                    },
                    "placed",
                ),
                (
                    E::Passed {
                        seat: 0,
                        ended: None,
                    },
                    "passed",
                ),
                (
                    E::Exchanged {
                        seat: 0,
                        count: 2,
                        ended: None,
                    },
                    "exchanged",
                ),
                (E::Resigned { seat: 0 }, "resigned"),
                (E::ForceResigned { seat: 0 }, "force_resigned"),
                (E::TimedOut { seat: 0 }, "timed_out"),
                (E::Created, "created"),
                (E::InvitationAccepted { seat: 1 }, "invitation_accepted"),
                (E::InvitationDeclined { seat: 1 }, "invitation_declined"),
                (E::SeatWithdrawn { seat: 1 }, "seat_withdrawn"),
                (E::SeatAdded { seat: 1 }, "seat_added"),
                (E::SeatsSwapped { a: 1, b: 2 }, "seats_swapped"),
                (E::KeepRequested, "keep_requested"),
                (E::SeatHidden { seat: None }, "seat_hidden"),
                (E::ReminderSent { seat: 0 }, "reminder_sent"),
                (E::Started, "started"),
                (E::Aborted, "aborted"),
                (
                    E::UserDetailsUpdated { player: "p".into() },
                    "user_details_updated",
                ),
                (
                    E::ChatPosted {
                        seat: None,
                        player: "p".into(),
                    },
                    "chat_posted",
                ),
                (
                    E::EditionChanged {
                        variant: "german".into(),
                    },
                    "edition_changed",
                ),
                (
                    E::MoveTimeLimitChanged {
                        move_time_limit_seconds: 7200,
                    },
                    "move_time_limit_changed",
                ),
                (E::Unknown, "unknown"),
            ],
            22,
        );
        pin(
            &[
                (
                    ChatContentDto::Posted {
                        player_id: "p".into(),
                        body: "hi".into(),
                    },
                    "posted",
                ),
                (
                    ChatContentDto::EditionChanged {
                        variant: "german".into(),
                    },
                    "edition_changed",
                ),
                (
                    ChatContentDto::MoveTimeLimitChanged {
                        move_time_limit_seconds: 7200,
                    },
                    "move_time_limit_changed",
                ),
                (ChatContentDto::Unknown, "unknown"),
            ],
            4,
        );
        pin(
            &[
                (
                    ServerMessageDto::State {
                        game: empty_game(),
                        because: None,
                    },
                    "state",
                ),
                (ServerMessageDto::Seats { seats: vec![] }, "seats"),
                (
                    ServerMessageDto::GameRemoved {
                        game_id: "g".into(),
                    },
                    "game_removed",
                ),
            ],
            3,
        );
        pin(
            &[
                (
                    InvitationDto::ByName {
                        addressee_id: "p".into(),
                    },
                    "by_name",
                ),
                (
                    InvitationDto::Email {
                        addressee_id: None,
                        address: None,
                    },
                    "email",
                ),
                (InvitationDto::Open, "open"),
            ],
            3,
        );
    }

    /// The enums written as plain strings, value by value; each list is
    /// whole, as `every_variant_is_counted` keeps it.
    #[test]
    fn every_string_enum_s_values_are_pinned() {
        let text = |v: serde_json::Value| v.as_str().unwrap().to_string();
        let departures = [
            (DepartureDto::Resigned, "resigned"),
            (DepartureDto::ForceResigned, "force_resigned"),
            (DepartureDto::TimedOut, "timed_out"),
        ];
        for (value, written) in departures {
            assert_eq!(text(serde_json::to_value(value).unwrap()), written);
        }
        let moves = [
            (MoveTypeDto::Place, "place"),
            (MoveTypeDto::Pass, "pass"),
            (MoveTypeDto::Exchange, "exchange"),
            (MoveTypeDto::Resign, "resign"),
            (MoveTypeDto::ForceResign, "force_resign"),
            (MoveTypeDto::Timeout, "timeout"),
            (MoveTypeDto::RackAdjustment, "rack_adjustment"),
        ];
        for (value, written) in moves {
            assert_eq!(text(serde_json::to_value(value).unwrap()), written);
        }
        let relationships = [
            (GameRelationship::YourTurn, "your_turn"),
            (GameRelationship::Participant, "participant"),
            (GameRelationship::Creator, "creator"),
            (GameRelationship::Invited, "invited"),
        ];
        for (value, written) in relationships {
            assert_eq!(text(serde_json::to_value(value).unwrap()), written);
        }
        assert_eq!(
            text(serde_json::to_value(InfoReason::GameAlreadyStarted).unwrap()),
            "GAME_ALREADY_STARTED"
        );
        let unknown: InfoReason = serde_json::from_str(r#""SOMETHING_NEWER""#).unwrap();
        assert_eq!(unknown, InfoReason::Unknown);
    }

    /// A client built before a kind of entry existed reads the rest of the chat.
    #[test]
    fn a_chat_entry_of_an_unknown_kind_is_read_as_unknown() {
        let read: ChatMessageDto = serde_json::from_str(
            r#"{"id":"m","created_at":5,"kind":"something_newer","extra":{"x":1}}"#,
        )
        .unwrap();
        assert_eq!(
            read,
            ChatMessageDto {
                id: "m".into(),
                created_at: 5,
                content: ChatContentDto::Unknown,
            }
        );
    }

    fn empty_game() -> GameStateDto {
        GameStateDto {
            id: "g".into(),
            version: 1,
            turn: 0,
            status: GameStatus::Waiting,
            creator_player_id: "p".into(),
            variant: "official".into(),
            language: "sowpods".into(),
            board_layout: "standard".into(),
            current_seat: 0,
            winner_seat: None,
            final_bonus_seat: None,
            final_bonus_points: None,
            bag_count: 0,
            move_time_limit_seconds: 60,
            turn_started_at: 0,
            seats: vec![],
            board: vec![],
            moves: vec![],
            messages: vec![],
            players: vec![],
        }
    }

    #[test]
    fn only_a_placement_is_a_board_change_and_only_chat_is_periphery() {
        let placed = GameEventDto::Placed {
            seat: 0,
            main_word: "CAT".into(),
            score: 10,
            ended: None,
        };
        let chat = GameEventDto::ChatPosted {
            seat: None,
            player: "p".into(),
        };
        assert_eq!(placed.category(), ChangeCategory::Board);
        assert_eq!(chat.category(), ChangeCategory::Periphery);
        assert_eq!(GameEventDto::Started.category(), ChangeCategory::Game);
        assert_eq!(GameEventDto::Unknown.category(), ChangeCategory::Game);
    }

    #[test]
    fn a_frame_with_an_event_of_an_unknown_kind_is_read_with_the_game_intact() {
        let game = GameStateDto {
            version: 9,
            turn: 4,
            status: GameStatus::Active,
            current_seat: 1,
            bag_count: 70,
            turn_started_at: 1_800_000_000,
            seats: vec![SeatDto {
                id: 1,
                number: 0,
                player_id: Some("p".into()),
                state: SeatStateDto::Playing,
                rack: Some(SeatRackDto::Hidden { count: 7 }),
                score: Some(12),
            }],
            board: vec![BoardCellDto {
                premium: PremiumDto::DoubleWord,
                letter: Some("A".into()),
                is_blank: false,
            }],
            moves: vec![MoveRecordDto {
                move_number: 1,
                seat_number: 0,
                move_type: MoveTypeDto::Pass,
                main_word: None,
                score_delta: 0,
                positions: vec![],
                elapsed_us: Some(5),
            }],
            messages: vec![ChatMessageDto {
                id: "m".into(),
                created_at: 1_800_000_000,
                content: ChatContentDto::Posted {
                    player_id: "p".into(),
                    body: "hi".into(),
                },
            }],
            players: vec![PlayerRefDto {
                id: "p".into(),
                display_name: "Pat".into(),
                current_rating: Some(1500.0),
            }],
            ..empty_game()
        };
        // `because` is the one place a frame carries an event.
        let sent = ServerMessageDto::State {
            game,
            because: Some(GameEventDto::Passed {
                seat: 0,
                ended: None,
            }),
        };
        let mut json = serde_json::to_value(&sent).unwrap();
        json["because"] = serde_json::json!({"kind": "a_new_event", "seat": 3, "extra": {"x": 1}});

        let read: ServerMessageDto = serde_json::from_str(&json.to_string()).unwrap();

        let ServerMessageDto::State { game, .. } = sent else {
            unreachable!("built as a state frame");
        };
        assert_eq!(
            read,
            ServerMessageDto::State {
                game,
                because: Some(GameEventDto::Unknown),
            }
        );
    }
}
