//! The game as one viewer may see it, and what a subscriber is told.

use rules_shared::{BoardState, Position, Rack, VariantRules};

use crate::GameEventDto;

/// A game, for as long as it exists.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GameId(pub String);

/// An account: a person's or a bot's.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlayerId(pub String);

/// A seat's name for as long as its game exists: one more than the highest in
/// the game, never reused, unchanged by the start (71-04, *The seat*).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SeatId(pub u32);

/// An edition the registry knows, retired ones included. Only a known name
/// can be held, so its rules can always be had.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Variant(String);

impl Variant {
    /// `None` for a name no edition has.
    pub fn new(name: &str) -> Option<Self> {
        VariantRules::by_name_including_retired(name).map(|_| Self(name.to_string()))
    }

    /// The edition's registry name.
    pub fn name(&self) -> &str {
        &self.0
    }

    /// The edition's rules.
    pub fn rules(&self) -> VariantRules {
        VariantRules::by_name_including_retired(&self.0)
            .expect("a Variant is made only from a known edition's name")
    }
}

/// Where a game has got to: waiting for its start, in play, or over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameStatus {
    Waiting,
    Active,
    Finished,
    Aborted,
}

impl GameStatus {
    /// Finished or aborted: nothing more happens in it.
    pub fn is_over(self) -> bool {
        matches!(self, Self::Finished | Self::Aborted)
    }
}

/// The game as one viewer is entitled to see it: what a client can rebuild.
/// It is not the server's game: a client has no bag and no other player's
/// tiles, and a withheld rack is [`SeatRack::Hidden`], never an empty one.
#[derive(Debug, Clone, PartialEq)]
pub struct GameView {
    pub game_id: GameId,
    /// Moves on every change a client could be shown.
    pub version: i64,
    /// Moves on every turn; shown to the player.
    pub turn: i64,
    pub status: GameStatus,
    pub creator: PlayerId,
    pub variant: Variant,
    pub language: String,
    pub board_layout: String,
    /// The turn-order number of the seat on turn.
    pub current_seat: u8,
    pub winner_seat: Option<u8>,
    /// Set only when the game ended because someone went out.
    pub final_bonus: Option<FinalBonus>,
    pub bag_count: u16,
    pub move_time_limit_seconds: u64,
    pub turn_started_at: i64,
    pub seats: Vec<SeatView>,
    pub board: BoardState,
    pub moves: Vec<MoveRecord>,
    /// Only the chat this viewer may read.
    pub messages: Vec<ChatMessage>,
    /// Every player the game mentions, with what a game shows of them.
    pub players: Vec<PlayerRef>,
}

impl GameView {
    /// The turn-order number of the seat with this id, while it is in the
    /// game.
    pub fn number_of(&self, id: SeatId) -> Option<u8> {
        self.seats.iter().find(|s| s.id == id).map(|s| s.number)
    }

    /// The seat with this id, if the game has it.
    pub fn seat(&self, id: SeatId) -> Option<&SeatView> {
        self.seats.iter().find(|s| s.id == id)
    }

    /// What the view shows of an account it mentions.
    pub fn player(&self, id: &PlayerId) -> Option<&PlayerRef> {
        self.players.iter().find(|p| &p.id == id)
    }
}

/// One seat as its viewer may see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatView {
    pub id: SeatId,
    /// The turn order; the start renumbers it.
    pub number: u8,
    /// Set once it is known: at creation for the creator's, a bot's or a
    /// named seat, otherwise when the seat is claimed.
    pub player: Option<PlayerId>,
    pub state: SeatState,
}

/// Where a seat has got to (71-04, *The model*). A state that cannot have a
/// thing does not carry it: a claimed seat has no rack and no score, and a
/// departed seat no rack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeatState {
    /// Pending. Never the invitation's id: whoever has it may answer an
    /// emailed invitation by its link.
    Invited(Invitation),
    Claimed,
    /// Terminal. `address`: the typed email of a seat by email, for the
    /// creator alone (INV-6).
    Declined {
        address: Option<String>,
    },
    /// Terminal.
    Withdrawn,
    Playing {
        rack: SeatRack,
        score: i32,
    },
    Departed {
        score: i32,
        how: Departure,
    },
}

/// How an invited seat is to be filled, fixed when the seat is added, as one
/// viewer may see it. Each kind holds only what it can ever show, so the
/// server's `view_for` only leaves things out and never has a shape to
/// refuse (DA ruling, 2026-12-13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invitation {
    /// A player by display name, shown to everybody.
    ByName { addressee: PlayerId },
    /// An email: `addressee`, once resolved, for the addressee alone
    /// (INV-6); `address`, the typed email, for the creator alone.
    Email {
        addressee: Option<PlayerId>,
        address: Option<String>,
    },
    /// Any signed-in player: no addressee and no address.
    Open,
}

/// How a seat left a game in play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Departure {
    Resigned,
    ForceResigned,
    TimedOut,
}

/// A rack: the tiles for the viewer's own seat, only how many for another's.
/// How many is public; which is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeatRack {
    Visible(Rack),
    Hidden(u8),
}

/// One record of the move history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveRecord {
    pub number: i64,
    pub seat: u8,
    pub kind: MoveKind,
    pub main_word: Option<String>,
    pub score_delta: i32,
    pub positions: Vec<Position>,
    pub elapsed_us: Option<u64>,
}

/// What one record of the move history records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveKind {
    Place,
    Pass,
    Exchange,
    Resign,
    ForceResign,
    Timeout,
    /// Not a turn: an end-of-game rack adjustment. The scoreless count and
    /// any lookup of the last move skip it.
    RackAdjustment,
}

impl MoveKind {
    /// Whether this record is a turn, as the scoreless count and the last
    /// move read it.
    pub fn is_turn(self) -> bool {
        !matches!(self, Self::RackAdjustment)
    }
}

/// One entry of a game's chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: String,
    pub created_at: i64,
    pub content: ChatContent,
}

/// What an entry of the chat says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatContent {
    /// A player's message.
    Posted { player: PlayerId, body: String },
    /// From the game itself: its creator changed the edition, by its registry
    /// name, before the start.
    EditionChanged { variant: String },
    /// From the game itself: its creator changed the time per move.
    MoveTimeLimitChanged { move_time_limit_seconds: u64 },
    /// An entry this build does not know, which is not shown.
    Unknown,
}

impl ChatMessage {
    /// Whether `viewer` received this entry, so that it may be unread to them:
    /// a message somebody else posted, or a change of the game's terms to
    /// everybody but the creator, who made it.
    pub fn is_received_by(&self, viewer: &PlayerId, creator: &PlayerId) -> bool {
        match &self.content {
            ChatContent::Posted { player, .. } => player != viewer,
            ChatContent::EditionChanged { .. } | ChatContent::MoveTimeLimitChanged { .. } => {
                creator != viewer
            }
            ChatContent::Unknown => false,
        }
    }
}

/// The end-of-game rack bonus, when someone went out: the seat that received
/// everyone else's remaining rack value, and how many points that was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinalBonus {
    /// The turn-order number of the seat that went out.
    pub seat: u8,
    pub points: i32,
}

/// What a game shows of a person it mentions but does not own. Looked up
/// when the view is built, never copied into the game.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerRef {
    pub id: PlayerId,
    pub display_name: String,
    pub current_rating: Option<f64>,
}

/// One seat of one game, by its id, not its number, which the start changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeatRef {
    pub game_id: GameId,
    pub seat: SeatId,
}

/// What a subscriber is told.
#[derive(Debug, Clone, PartialEq)]
// An update is received, read and dropped, never held in bulk, so the size of
// its largest variant costs nothing worth a box.
#[allow(clippy::large_enum_variant)]
pub enum GameUpdate {
    /// A game's new state, and the event that produced it. `because` is
    /// `None` on the first view and when the receiver skipped states.
    Game {
        view: GameView,
        because: Option<GameEventDto>,
    },
    /// The account's list of seats: each it is the player of, or the
    /// addressee of while `Invited`, until the start drops it.
    Seats(Vec<SeatRef>),
    /// The game no longer exists; nothing more follows for it.
    GameRemoved(GameId),
}
