use std::sync::Arc;
use std::time::Duration;

use api::Reason;
use api::{
    BoardCellDto, ChatMessageDto, DirectionDto, EngineProfileDto, GameStateDto, GameStatus,
    MoveCandidateDto, MoveRecordDto, ParticipantDto, PositionDto, PremiumDto, RackDto,
    SeatInvitationStatus, SeatKind, TileDto, TilePlacementDto,
};
use engine_core::{EngineAction, EngineMetadata, EngineRequest, GameEngine, GreedyEngine};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use rules_shared::{
    Alphabet, BoardCell, BoardState, Direction, FilledCell, GameState, Letter, MoveCandidate, Rack,
    RulesEngine, Tile, TilePlacement, VariantRules,
};
use serde::{Deserialize, Serialize};

use game_wire::{GameMessage, PlayerId};

use crate::persistence::InvitationRecord;

/// **A refusal by a game's own rules**, naming its `Reason` so the handler that
/// passes it on has no status to choose: `ApiProblem` takes the reason and the
/// sentence as they are. The sentence is the rules engine's own for a move,
/// which is why a rule's refusal is `MoveRefused` until #71 Core gives each
/// `ApplyError` variant a reason of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub reason: Reason,
    pub message: String,
    /// The value outside a limit the API states, where the refusal is one.
    pub violation: Option<api::Violation>,
}

impl Refusal {
    pub fn new(reason: Reason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            violation: None,
        }
    }

    /// **A defect the caller cannot fix**: the body says the one 500 sentence
    /// and nothing of the cause, which goes to the log under the request's ID
    /// (an engine's id, a join error, a `Debug` of a rule's own error).
    pub fn defect(reason: Reason, cause: impl std::fmt::Display) -> Self {
        tracing::error!(
            %cause,
            request_id = crate::app::error::current_request_id(),
            "a game rule reached a state it should not"
        );
        Self::new(reason, crate::app::error::INTERNAL_MESSAGE)
    }

    /// Says which value crossed which limit.
    pub fn with_violation(mut self, field: &str, value: u64, limit: u64) -> Self {
        self.violation = Some(api::Violation {
            field: field.to_string(),
            value,
            limit,
            reason: self.reason,
        });
        self
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// `refusal!(reason, "words {}", value)`: a `Refusal` whose sentence is
/// built at run time. The literal stays the macro's first string so
/// `scripts/develop/check-api-errors.py` reads it as it reads
/// `Refusal::new(reason, "words")`.
macro_rules! refusal {
    ($reason:expr, $($words:tt)+) => {
        Refusal::new($reason, format!($($words)+))
    };
}

mod apply;
pub use apply::{Applied, ApplyError, Finish, GameCommand, GameEnd, GameEvent, SystemMessage};

#[derive(Clone)]
pub struct EngineRegistry {
    pub engines: Vec<Arc<dyn GameEngine>>,
}

impl Default for EngineRegistry {
    fn default() -> Self {
        Self {
            engines: vec![Arc::new(GreedyEngine::new())],
        }
    }
}

impl EngineRegistry {
    pub fn metadata(&self) -> Vec<EngineProfileDto> {
        self.engines
            .iter()
            .map(|engine| engine_profile_from_metadata(engine.metadata()))
            .collect()
    }

    pub fn find(&self, id: &str) -> Option<Arc<dyn GameEngine>> {
        self.engines
            .iter()
            .find(|engine| engine.metadata().id == id)
            .cloned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveRecord {
    pub move_number: i64,
    pub seat_number: u8,
    pub move_type: String,
    pub main_word: Option<String>,
    pub score_delta: i32,
    pub description: String,
    /// Board squares this move placed a tile on — empty for anything but
    /// `"place"` (pass/exchange/resign/timeout touch no squares). `#[serde(default)]`
    /// so game snapshots persisted before this field existed still deserialize.
    #[serde(default)]
    pub positions: Vec<PositionDto>,
    /// How long this move took, in microseconds — a human's turn wall-clock or
    /// a bot's compute time (see `api::MoveRecordDto.elapsed_us`). `#[serde(default)]`
    /// so pre-field snapshots still deserialize.
    #[serde(default)]
    pub elapsed_us: Option<u64>,
}

/// A single chat message posted to a game. `player_id`/`display_name` are
/// denormalized snapshots at send time (matching `ParticipantState.display_name`'s
/// own precedent of not joining back to `players`), not a live lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessageRecord {
    pub id: String,
    pub player_id: String,
    pub display_name: String,
    pub body: String,
    #[serde(deserialize_with = "deserialize_i64_flexible")]
    pub created_at: i64,
}

/// Cap on a single chat message's length — plain hygiene, not intended to be
/// user-configurable.
pub(crate) const MAX_CHAT_MESSAGE_LEN: usize = 1000;

/// What a specific caller (identified by `player_id`, or `None` if not
/// logged in) is allowed to see of a game's full state. Distinct from
/// `GameSummaryDto`'s visibility (creator/participant/invited, used by
/// `list_games`), which is unaffected by any of this — a `Waiting` game
/// with an open or named invitation has nothing to redact yet (empty
/// board, no moves, zero scores), so an invitee who hasn't accepted only
/// ever needs the summary, never the full `GameStateDto` this gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerAccess {
    /// Not logged in, or logged in but neither the creator nor a seated
    /// participant of this specific game. Callers must reject outright
    /// (401/403) rather than return a redacted-to-nothing payload.
    Rejected,
    /// Created this game but holds no seat in it (e.g. watching a Bot
    /// Showdown they set up). Sees board/moves/participants, never any
    /// rack, never chat.
    Creator,
    /// Holds a seat. Sees everything the creator sees, plus chat, plus
    /// their own rack (other seats' racks stay redacted).
    Participant { seat_number: u8 },
}

/// The single shared authorization check for a game's full state — used
/// identically by every HTTP handler that returns a `GameStateDto` and by
/// the `game_events` WebSocket, so the rule can't drift between them.
pub fn resolve_viewer_access(session: &GameSession, player_id: Option<&str>) -> ViewerAccess {
    let Some(player_id) = player_id else {
        return ViewerAccess::Rejected;
    };
    // Participant checked first: a creator who also claimed a seat (e.g.
    // the "vs Engine"/"Play Friend" presets) must resolve to the strictly
    // more-permissive `Participant` tier, not `Creator`.
    if let Some(participant) = session
        .participants
        .iter()
        .find(|participant| participant.player_id.as_deref() == Some(player_id))
    {
        return ViewerAccess::Participant {
            seat_number: participant.seat_number,
        };
    }
    if session.creator_player_id.as_deref() == Some(player_id) {
        return ViewerAccess::Creator;
    }
    ViewerAccess::Rejected
}

/// Redacts a fully-built `GameStateDto` down to what `access` is allowed to
/// see. Deliberately a separate step from `to_dto()` itself — `to_dto()` is
/// also used internally for persistence and as the canonical broadcast
/// payload, both of which need full fidelity; redaction only happens at the
/// point a `GameStateDto` actually leaves the server to a specific caller.
/// Callers must have already turned `ViewerAccess::Rejected` into a 401/403
/// before reaching here — this function has no rejected case to handle.
pub fn redact_game_state(mut dto: GameStateDto, access: &ViewerAccess) -> GameStateDto {
    let visible_seat = match access {
        ViewerAccess::Rejected => None,
        ViewerAccess::Creator => None,
        ViewerAccess::Participant { seat_number } => Some(*seat_number),
    };
    for (seat_number, rack) in dto.racks.iter_mut().enumerate() {
        if visible_seat != Some(seat_number as u8) {
            *rack = RackDto {
                counts: Vec::new(),
                blanks: 0,
            };
        }
    }
    if !matches!(access, ViewerAccess::Participant { .. }) {
        dto.messages.clear();
    }
    // The address a seat was invited at exists for the creator's re-send
    // button, so the creator is the one viewer who sees it. A seated opponent
    // or a WebSocket subscriber at any other tier does not — `to_dto()` carries
    // it at full fidelity for persistence, and this is where it leaves.
    if !viewer_is_creator(&dto, access) {
        for participant in &mut dto.participants {
            participant.invited_email = None;
        }
    }
    dto
}

/// Whether `access` is the game's creator: either as such, or seated — a
/// creator with a seat of their own resolves to `Participant`, since
/// `resolve_viewer_access` checks the seat first.
fn viewer_is_creator(dto: &GameStateDto, access: &ViewerAccess) -> bool {
    match access {
        ViewerAccess::Creator => true,
        ViewerAccess::Participant { seat_number } => dto
            .participants
            .iter()
            .find(|participant| participant.seat_number == *seat_number)
            .and_then(|participant| participant.player_id.as_deref())
            .is_some_and(|player_id| dto.creator_player_id.as_deref() == Some(player_id)),
        ViewerAccess::Rejected => false,
    }
}

/// Fills in each unclaimed Human seat's `invitation_status` from that
/// seat's invitation history. Deliberately a separate post-processing step
/// from `to_dto()` itself, same reasoning as `redact_game_state` — `to_dto`
/// is synchronous and has no database access, while invitation records
/// live in SQLite, so only the handlers where this is actually meaningful
/// (a `Waiting` game) fetch `invitations` (via
/// `persistence::get_invitations_for_game`) and call this; everywhere else
/// every seat is already claimed by the time it matters (`start_game`
/// requires full seating), so `invitation_status: None` from `to_dto()`
/// is already correct and this call is skipped entirely.
pub fn attach_invitation_status(
    participants: &mut [api::ParticipantDto],
    invitations: &[InvitationRecord],
) {
    for participant in participants.iter_mut() {
        if participant.kind != SeatKind::Human || participant.player_id.is_some() {
            continue;
        }
        // A seat can accumulate more than one invitation over time (sent,
        // rejected, resent) — the most recent one is what's live, matching
        // how `invite_player_to_game` itself only ever blocks on a
        // *pending* one existing already, not on history.
        let latest = invitations
            .iter()
            .filter(|invitation| invitation.seat_number == participant.seat_number)
            .max_by(|a, b| a.created_at.cmp(&b.created_at));
        participant.invitation_status = Some(match latest.map(|i| i.status.as_str()) {
            Some("pending") => SeatInvitationStatus::Pending,
            Some("rejected") => SeatInvitationStatus::Rejected,
            // "accepted" can't happen here (player_id would be Some, we'd
            // have `continue`d above) and "cancelled" means a past
            // invitation was superseded/withdrawn — both, plus no
            // invitation at all, mean this seat hasn't been (re)sent yet.
            _ => SeatInvitationStatus::NotSent,
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantState {
    pub seat_number: u8,
    pub kind: SeatKind,
    pub display_name: String,
    pub player_id: Option<String>,
    pub engine_id: Option<String>,
    pub score: i32,
    pub rack: Rack,
    pub resigned: bool,
    /// This seat's player has hidden the (finished) game from their own
    /// games list — see `GameSession::remove_for_player`. Purely a
    /// per-viewer display concern: the game itself, and every other
    /// participant's view of it, is completely unaffected. Missing on any
    /// game persisted before this field existed, same as `resigned` would
    /// be if it were added today.
    #[serde(default)]
    pub removed_by_player: bool,
    /// Set only for a seat created with `api::SeatClaim::Email`, and only
    /// until claimed — see `api::ParticipantDto.invited_email`'s doc
    /// comment. Missing on any game persisted before this field existed,
    /// same as `removed_by_player`.
    #[serde(default)]
    pub invited_email: Option<String>,
    /// The `turn_number` a "your time is running low" reminder email was
    /// last sent for on this seat, if any — compared against the live
    /// `turn_number` to tell whether one is still owed this turn. Never
    /// needs resetting: a new turn always has a `turn_number` that doesn't
    /// match whatever was stored here. Missing on any game persisted
    /// before this field existed, same as `removed_by_player`.
    #[serde(default)]
    pub reminder_sent_turn: Option<i64>,
}

/// A game as persistence stores it, every field of [`GameSession`]: what
/// `GameSession::from_snapshot` builds a session from.
#[derive(Debug, Clone)]
pub struct GameSnapshot {
    pub id: String,
    pub status: GameStatus,
    pub variant: String,
    pub language: String,
    pub board_layout: String,
    pub turn: i64,
    pub current_seat: u8,
    pub winner_seat: Option<u8>,
    pub final_bonus_seat: Option<u8>,
    pub final_bonus_points: Option<i32>,
    pub creator_player_id: Option<String>,
    pub removed_by_creator: bool,
    pub random_seed: u64,
    pub rules: VariantRules,
    pub state: GameState,
    pub bag: Vec<Tile>,
    pub participants: Vec<ParticipantState>,
    pub moves: Vec<MoveRecord>,
    pub messages: Vec<ChatMessageRecord>,
    pub consecutive_scoreless_turns: u8,
    pub move_time_limit_seconds: u64,
    pub turn_started_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub version: i64,
}

/// Number of consecutive scoreless plays (passes or exchanges), summed
/// across all seats, that ends the game with no one going out. This is the
/// standard tournament rule; in heads-up (2-player) play it amounts to each
/// player passing three times in a row.
const SCORELESS_TURN_LIMIT: u8 = 6;

#[derive(Debug, Clone)]
pub struct GameSession {
    pub id: String,
    pub status: GameStatus,
    pub variant: String,
    pub language: String,
    pub board_layout: String,
    /// Turns taken since the game started: game state, which undo will walk
    /// back (71-03, *The session*). Private to this module and moved only by
    /// `apply`; read through [`GameSession::turn`].
    turn: i64,
    pub current_seat: u8,
    pub winner_seat: Option<u8>,
    /// Set only when someone went out (emptied their rack) — the standard
    /// end-of-game rack bonus, where every other seat's remaining rack
    /// value is deducted from them and handed to whoever went out. A
    /// scoreless-turn-limit ending or a resignation/timeout has no such
    /// transfer, so these stay `None` for those.
    pub final_bonus_seat: Option<u8>,
    pub final_bonus_points: Option<i32>,
    /// Who created this game — distinct from `participants`, since a
    /// creator isn't necessarily seated in it (e.g. Engine vs Engine).
    /// Lets `list_games` show a game to the person who set it up even when
    /// they hold no seat at all. `None` only for games persisted before
    /// this field existed.
    pub creator_player_id: Option<String>,
    /// The creator has hidden this (finished) game from their own games
    /// list — the `creator_player_id` counterpart to
    /// `ParticipantState::removed_by_player`. Belongs to the game itself
    /// rather than to any seat because an unseated creator (e.g. an Engine
    /// vs Engine game set up to watch) has no seat to carry the flag —
    /// `remove_for_player` only ever sets this when the caller isn't seated
    /// at all; a seated creator's removal goes on their own seat instead,
    /// same as any other participant.
    pub removed_by_creator: bool,
    pub random_seed: u64,
    pub rules: VariantRules,
    /// The board and its rules state. Private: only `apply` changes a game's
    /// play; read through [`GameSession::state`].
    state: GameState,
    /// The tiles left to draw. Private for the same reason; read through
    /// [`GameSession::bag`].
    bag: Vec<Tile>,
    /// The seats, in turn order. Private for the same reason; read through
    /// [`GameSession::participants`]. (Step 4a renames it `seats`.)
    participants: Vec<ParticipantState>,
    pub moves: Vec<MoveRecord>,
    pub messages: Vec<ChatMessageRecord>,
    pub consecutive_scoreless_turns: u8,
    pub move_time_limit_seconds: u64,
    /// Unix seconds (as a string, matching the rest of the codebase's
    /// timestamp convention) when `current_seat`'s turn began — reset every
    /// time the turn advances. Meaningless until the game is `Active`.
    pub turn_started_at: i64,
    /// Unix seconds when the game left `Waiting`, set once by `start`.
    /// `None` while waiting, and for a game saved before this field existed
    /// (its `games.started_at` column keeps whatever it already holds).
    pub started_at: Option<i64>,
    /// Unix seconds when the game became `Finished` or `Aborted`, set once
    /// by `end_game`. Held on the session so a later save (chat, a player
    /// removing the game) cannot move it; the retention sweep reads it back
    /// from `games.ended_at`.
    pub ended_at: Option<i64>,
    /// Counter of every change a client can see; it never decreases. Moved
    /// once per accepted command, by `apply` (71-03, *Which changes move which
    /// counter*), and by the seat writers that step 4a and 4b fold into
    /// `apply`. Surfaced on `GameStateDto.version` so clients can drop stale
    /// snapshots; `0` for a snapshot saved before it existed. Private; read
    /// through [`GameSession::version`].
    version: i64,
    /// Set by the deleter, under the game's lock, just before it removes the
    /// game from the games map. A handler that cloned the game's `Arc` before
    /// the removal and locks it afterwards finds this set and answers as for
    /// a game that does not exist, saving nothing (`AppState::lock_game`).
    /// Never persisted: a game loaded from its row is not deleted.
    pub deleted: bool,
}

impl GameSession {
    pub fn new(
        id: String,
        participants: Vec<ParticipantState>,
        creator_player_id: Option<String>,
        random_seed: u64,
        rules: VariantRules,
        move_time_limit_seconds: u64,
    ) -> Self {
        let dictionary = rules_shared::dictionary_by_name(&rules.language)
            .expect("game rules should reference a known dictionary");
        let state = GameState::new(&rules, dictionary);
        let mut bag = build_bag(&rules);
        shuffle_bag(&mut bag, random_seed);

        Self {
            id,
            status: GameStatus::Waiting,
            variant: rules.name.clone(),
            language: rules.language.clone(),
            // Board layout is bundled into the edition, not an independent
            // axis (see `VariantRules`) — the DTO field stays around for
            // display/API compatibility, mirroring the edition name.
            board_layout: rules.name.clone(),
            turn: 0,
            current_seat: 0,
            winner_seat: None,
            final_bonus_seat: None,
            final_bonus_points: None,
            creator_player_id,
            removed_by_creator: false,
            random_seed,
            rules,
            state,
            bag,
            participants,
            moves: Vec::new(),
            messages: Vec::new(),
            consecutive_scoreless_turns: 0,
            move_time_limit_seconds,
            turn_started_at: now_unix_seconds(),
            started_at: None,
            ended_at: None,
            version: 0,
            deleted: false,
        }
    }

    /// Builds a game from its stored snapshot: how persistence loads one. It
    /// places each field as it was saved and changes nothing: no counter moves
    /// and nothing is validated beyond what the snapshot's own types hold
    /// (71-03, *The one handler*).
    pub fn from_snapshot(snapshot: GameSnapshot) -> Self {
        let GameSnapshot {
            id,
            status,
            variant,
            language,
            board_layout,
            turn,
            current_seat,
            winner_seat,
            final_bonus_seat,
            final_bonus_points,
            creator_player_id,
            removed_by_creator,
            random_seed,
            rules,
            state,
            bag,
            participants,
            moves,
            messages,
            consecutive_scoreless_turns,
            move_time_limit_seconds,
            turn_started_at,
            started_at,
            ended_at,
            version,
        } = snapshot;
        Self {
            id,
            status,
            variant,
            language,
            board_layout,
            turn,
            current_seat,
            winner_seat,
            final_bonus_seat,
            final_bonus_points,
            creator_player_id,
            removed_by_creator,
            random_seed,
            rules,
            state,
            bag,
            participants,
            moves,
            messages,
            consecutive_scoreless_turns,
            move_time_limit_seconds,
            turn_started_at,
            started_at,
            ended_at,
            version,
            deleted: false,
        }
    }

    /// The version: every change a client can see, and never less than it
    /// was.
    pub fn version(&self) -> i64 {
        self.version
    }

    /// The turn counter: turns taken since the start.
    pub fn turn(&self) -> i64 {
        self.turn
    }

    /// The seats, in turn order.
    pub fn participants(&self) -> &[ParticipantState] {
        &self.participants
    }

    /// The board and its rules state.
    pub fn state(&self) -> &GameState {
        &self.state
    }

    /// The tiles left to draw.
    pub fn bag(&self) -> &[Tile] {
        &self.bag
    }

    /// Test fixtures set a rack or a bag to a position a test needs. Not
    /// compiled into the server: a test builds the rest of a game through
    /// `new` and `apply`.
    #[cfg(test)]
    pub(crate) fn participants_mut(&mut self) -> &mut Vec<ParticipantState> {
        &mut self.participants
    }

    #[cfg(test)]
    pub(crate) fn bag_mut(&mut self) -> &mut Vec<Tile> {
        &mut self.bag
    }

    /// The one way a game reaches `Finished` or `Aborted`: sets the terminal
    /// status and stamps `ended_at` the first time, so every ending path
    /// records the same moment and a repeat call cannot move it.
    fn end_game(&mut self, status: GameStatus, now: i64) {
        self.status = status;
        self.ended_at.get_or_insert(now);
    }

    /// Record that something about this game changed, for a change the
    /// session itself cannot see.
    ///
    /// A seat's invitation status lives in `game_invitations`, not on the
    /// `GameSession`, so sending, accepting, declining or withdrawing an
    /// invitation alters what a client displays without altering anything
    /// here. `version` is what every client checks — an update whose version
    /// has not moved is discarded, by broadcast and by explicit refresh
    /// alike — so those handlers have to say so themselves.
    pub fn touch(&mut self) {
        self.mark_changed();
    }

    /// Moves the version for the seat writers below, which step 4a and 4b
    /// fold into `apply`. Everything that plays the game goes through
    /// `apply`, which moves the version itself, once per accepted command.
    fn mark_changed(&mut self) {
        self.version += 1;
    }

    /// Attach a player to a seat — the second half of accepting an invitation,
    /// once `claim_invitation` has decided who won the race for it.
    ///
    /// A method rather than a handler-side mutation, and that is the whole
    /// point. Every mutation must bump `version`, because the client applies
    /// an incoming state only on a strictly greater one
    /// (`should_apply_update`). Accepting an invitation used to be written
    /// inline in the handler, so the version never moved: the broadcast
    /// arrived carrying a version the client already had and was discarded,
    /// and so was the response to an explicit Refresh, since the same guard
    /// applies to every incoming DTO. Only a full page reload recovered.
    ///
    /// Returns `false` if there is no such seat, leaving the game untouched.
    pub fn claim_seat(&mut self, seat_number: u8, player_id: String, display_name: String) -> bool {
        let claimed = match self
            .participants
            .iter_mut()
            .find(|participant| participant.seat_number == seat_number)
        {
            Some(participant) => {
                participant.player_id = Some(player_id);
                participant.display_name = display_name;
                true
            }
            None => false,
        };
        if claimed {
            self.mark_changed();
        }
        claimed
    }

    /// Detach a deleted account from this game: unclaim any seats it held,
    /// and clear `creator_player_id` if it created the game.
    ///
    /// **Clearing the creator matters.** `caller_may_manage_game` matches
    /// `caller_player_id == Some(creator_id)`, so a creator id pointing at a
    /// deleted account can never be matched again — the game could never be
    /// started, aborted, or have its seats changed. `caller_may_manage_game`
    /// already handles a creatorless game deliberately, falling back to "any
    /// claimed-seat owner", so clearing it puts the game onto that path
    /// instead of into a dead end.
    ///
    /// Games are kept rather than deleted: other players' history is not the
    /// deleted account's to destroy.
    ///
    /// Returns whether anything changed, so the caller only persists and
    /// broadcasts the games that actually did.
    pub fn release_player(&mut self, player_id: &str) -> bool {
        let mut changed = false;
        for participant in &mut self.participants {
            if participant.player_id.as_deref() == Some(player_id) {
                participant.player_id = None;
                changed = true;
            }
        }
        if self.creator_player_id.as_deref() == Some(player_id) {
            self.creator_player_id = None;
            changed = true;
        }
        if changed {
            self.mark_changed();
        }
        changed
    }

    /// Whether this account holds a seat in a game that is under way. Used to
    /// refuse deleting an account mid-game: an unclaimed seat cannot take its
    /// turn, so the game waits on it until the move time limit retires the
    /// seat — and everyone else waits too.
    pub fn has_active_seat_for(&self, player_id: &str) -> bool {
        self.status == GameStatus::Active
            && self.participants.iter().any(|participant| {
                participant.player_id.as_deref() == Some(player_id) && !participant.resigned
            })
    }

    /// Swaps two seats' positions — and with them, turn order, since
    /// `current_seat`/rack refill/every other turn-taking mechanism walks
    /// `participants` by index (see `begin`, `place_move`, etc.), not
    /// by any separately-tracked ordering. Only meaningful before the game
    /// starts (turn order is fixed the moment play begins) and only once
    /// every seat is actually filled — this sidesteps the game's pending
    /// `game_invitations` rows (keyed by `seat_number`) ever going stale,
    /// since a pending invitation only exists for an unclaimed seat, and
    /// none can exist once every seat has a real occupant.
    pub fn swap_seats(&mut self, seat_a: u8, seat_b: u8) -> Result<(), Refusal> {
        if self.status != GameStatus::Waiting {
            return Err(Refusal::new(
                Reason::GameNotWaiting,
                "Seats can only be reordered before the game starts",
            ));
        }
        if self.participants.iter().any(|participant| {
            participant.kind == SeatKind::Human && participant.player_id.is_none()
        }) {
            return Err(Refusal::new(
                Reason::SeatsNotFilled,
                "Every seat must be filled before seats can be reordered",
            ));
        }
        let a = seat_a as usize;
        let b = seat_b as usize;
        if a >= self.participants.len() || b >= self.participants.len() {
            return Err(Refusal::new(Reason::UnknownSeat, "Unknown seat"));
        }
        if a != b {
            self.participants.swap(a, b);
            self.participants[a].seat_number = a as u8;
            self.participants[b].seat_number = b as u8;
        }
        self.mark_changed();
        Ok(())
    }

    /// Adds a new seat to the roster — appended at the end regardless of
    /// whatever `seat.seat_number` the caller set, since `GameSession`
    /// alone owns seat numbering (see `swap_seats`'s doc comment on why
    /// every other seat-touching method treats it as authoritative). A
    /// fresh Human seat starts unclaimed with no invitation of its own —
    /// sending one is a separate, explicit follow-up call (see
    /// `invite_player_to_game` in app.rs), not part of adding the seat.
    pub fn add_seat(&mut self, mut seat: ParticipantState) -> Result<(), Refusal> {
        if self.status != GameStatus::Waiting {
            return Err(Refusal::new(
                Reason::GameNotWaiting,
                "Seats can only be added before the game starts",
            ));
        }
        seat.seat_number = self.participants.len() as u8;
        self.participants.push(seat);
        self.mark_changed();
        Ok(())
    }

    /// Removes a seat entirely — never the creator's own, and only before
    /// the game starts (once `Active`, `force_resign` is the equivalent
    /// action for an unresponsive seat; removing one mid-game would break
    /// move history/scoring that already depends on it existing). Works
    /// regardless of claim status — this is also how the creator kicks a
    /// confirmed participant, not just cancels an outstanding invite.
    /// Renumbers every subsequent seat to keep `participants[i].seat_number
    /// == i`, an invariant relied on throughout (`place_move`,
    /// `resign_seat`, etc. all index straight into `participants` by seat
    /// number). The caller is responsible for keeping any `game_invitations`
    /// rows for those renumbered seats in sync — `GameSession` has no
    /// notion of invitations at all, that's a persistence-layer concern.
    pub fn remove_seat(&mut self, seat_number: u8) -> Result<(), Refusal> {
        if self.status != GameStatus::Waiting {
            return Err(Refusal::new(
                Reason::GameNotWaiting,
                "Seats can only be removed before the game starts",
            ));
        }
        let index = seat_number as usize;
        let participant = self
            .participants
            .get(index)
            .ok_or_else(|| Refusal::new(Reason::UnknownSeat, "Unknown seat"))?;
        if participant.player_id.is_some() && participant.player_id == self.creator_player_id {
            return Err(Refusal::new(
                Reason::CreatorSeatProtected,
                "The creator's own seat can't be removed",
            ));
        }
        self.participants.remove(index);
        for (new_index, participant) in self.participants.iter_mut().enumerate() {
            participant.seat_number = new_index as u8;
        }
        self.mark_changed();
        Ok(())
    }

    /// Lets whoever holds a claimed non-creator seat give it back up before
    /// the game starts — the seat stays in the roster (same `seat_number`,
    /// still `Human`), just unclaimed again, unlike `remove_seat` which
    /// deletes it outright. The caller is responsible for flipping that
    /// seat's invitation back to `"rejected"`, same
    /// persistence-is-a-separate-concern reasoning as `remove_seat`.
    pub fn withdraw_seat(&mut self, seat_number: u8) -> Result<(), Refusal> {
        if self.status != GameStatus::Waiting {
            return Err(Refusal::new(
                Reason::GameNotWaiting,
                "A seat can only be withdrawn before the game starts",
            ));
        }
        let participant = self
            .participants
            .get_mut(seat_number as usize)
            .ok_or_else(|| Refusal::new(Reason::UnknownSeat, "Unknown seat"))?;
        if participant.player_id.is_none() {
            return Err(Refusal::new(
                Reason::SeatNotClaimed,
                "That seat isn't claimed",
            ));
        }
        if participant.player_id == self.creator_player_id {
            return Err(Refusal::new(
                Reason::CreatorSeatProtected,
                "The creator's own seat can't be withdrawn",
            ));
        }
        participant.player_id = None;
        self.mark_changed();
        Ok(())
    }

    /// Deals the racks and begins play. `apply` has checked the game is
    /// `Waiting`.
    fn begin(&mut self, now: i64) {
        for participant in &mut self.participants {
            refill_rack(&mut participant.rack, &mut self.bag, self.rules.rack_size);
        }

        self.status = GameStatus::Active;
        self.turn = 1;
        self.current_seat = 0;
        self.turn_started_at = now;
        self.started_at = Some(now);
    }

    /// The number the next record takes.
    ///
    /// A sequence, not the turn. `move_number` used to be `turn_number`, which
    /// works only while every record advances the turn — and several do not.
    /// A seat resigning off turn, a creator force-resigning one, a timeout on
    /// a seat that was not on turn, and an abort all record without moving the
    /// game on, so the next record claimed a number already taken. That breaks
    /// `unique(game_id, move_number)` and the row id derived from it
    /// (`persistence::save_game`), and the failed write rolls back while this
    /// session keeps the change — leaving an aborted game that comes back
    /// alive on the next restart.
    ///
    /// Taken as the highest number so far rather than the count, because a
    /// database written by the old code may hold gaps, and a count would walk
    /// straight into one.
    ///
    /// **The name no longer describes it.** It numbers events, and a
    /// resignation, a retirement, an abort and a timeout are not moves. It is
    /// a per-game event sequence — which is the third counter of that shape
    /// here, alongside `version`, and whether they should be one is part of
    /// the design note on how a client knows a game changed.
    /// A move's turn so far, in microseconds, at second resolution: a human
    /// turn's wall clock.
    fn turn_elapsed_us(&self, now: i64) -> u64 {
        (now - self.turn_started_at).max(0) as u64 * 1_000_000
    }

    /// A play needs the game active and the seat on turn.
    fn ensure_active_turn(&self, seat_number: u8) -> Result<(), ApplyError> {
        if self.status != GameStatus::Active {
            return Err(ApplyError::GameNotActive);
        }
        if self.current_seat != seat_number {
            return Err(ApplyError::NotYourTurn { seat: seat_number });
        }
        Ok(())
    }

    fn next_move_number(&self) -> i64 {
        self.moves
            .iter()
            .map(|record| record.move_number)
            .max()
            .unwrap_or(0)
            + 1
    }

    /// Retires the seat on turn, exactly as if its player had resigned, once
    /// it has sat on its turn past `move_time_limit_seconds`. Removes just
    /// this seat and moves play on to the next active one (see
    /// `handle_seat_exit`). `apply` has checked the turn is overdue; the
    /// scheduler and `expire_overdue_turn` find the overdue turns and send
    /// `SystemMessage::TimeOut`.
    fn time_out(&mut self, seat: u8, now: i64) -> Result<Option<GameEnd>, ApplyError> {
        let participant = self
            .participants
            .get_mut(seat as usize)
            .ok_or(ApplyError::UnknownSeat { seat })?;
        participant.resigned = true;
        let display_name = participant.display_name.clone();
        // The timeout path sets `resigned` itself rather than going through
        // `finish_via_resignation`, so it needs this call too. Two places
        // retire a seat; both must return its tiles, or a timeout strands a
        // rack exactly as a resignation used to.
        self.return_rack_to_bag(seat);
        let next_move_number = self.next_move_number();
        self.moves.push(MoveRecord {
            move_number: next_move_number,
            seat_number: seat,
            move_type: "timeout".to_string(),
            main_word: None,
            score_delta: 0,
            positions: Vec::new(),
            description: format!("{display_name} was retired for exceeding the move time limit"),
            elapsed_us: None,
        });
        Ok(self.handle_seat_exit(seat, now))
    }

    /// Seconds left before the current seat's turn times out (see
    /// `time_out`), or `None` if the game isn't active or
    /// `turn_started_at` fails to parse. Saturates at zero rather than
    /// going negative once the deadline has already passed.
    pub fn seconds_remaining_on_turn(&self) -> Option<u64> {
        if self.status != GameStatus::Active {
            return None;
        }
        let started = self.turn_started_at;
        let elapsed = now_unix_seconds().saturating_sub(started).max(0) as u64;
        Some(self.move_time_limit_seconds.saturating_sub(elapsed))
    }

    /// A lightweight summary for games-list views. `last_activity_at` is
    /// supplied by the caller since move timestamps live in the persistence
    /// layer, not on `GameSession` itself.
    pub fn to_summary_dto(&self, last_activity_at: i64) -> api::GameSummaryDto {
        api::GameSummaryDto {
            id: self.id.clone(),
            status: self.status,
            variant: self.variant.clone(),
            current_seat: self.current_seat,
            participants: self
                .participants
                .iter()
                .map(|participant| ParticipantDto {
                    seat_number: participant.seat_number,
                    kind: participant.kind.clone(),
                    display_name: participant.display_name.clone(),
                    player_id: participant.player_id.clone(),
                    engine_id: participant.engine_id.clone(),
                    score: participant.score,
                    // Not meaningful in a list-view summary.
                    invitation_status: None,
                    invited_email: participant.invited_email.clone(),
                    rating_before: None,
                    rating_after: None,
                    current_rating: None,
                    resigned: participant.resigned,
                })
                .collect(),
            last_activity_at,
            move_time_limit_seconds: self.move_time_limit_seconds,
            turn_started_at: self.turn_started_at,
            // Caller-relative; `list_games` narrows it to messages the
            // requester did not send. Defaulted to the newest of any sender so
            // a caller-less summary still means "there has been chat".
            last_message_received_at: self.messages.last().map(|message| message.created_at),
            // Caller-relative fields — `list_games` fills these in per
            // requester since "why does this game show up" depends on who's
            // asking, not on the game itself.
            relationship: api::GameRelationship::Participant,
            invitation_id: None,
        }
    }

    pub fn to_dto(&self) -> GameStateDto {
        GameStateDto {
            id: self.id.clone(),
            version: self.version,
            status: self.status,
            creator_player_id: self.creator_player_id.clone(),
            variant: self.variant.clone(),
            language: self.language.clone(),
            board_layout: self.board_layout.clone(),
            turn_number: self.turn,
            current_seat: self.current_seat,
            winner_seat: self.winner_seat,
            final_bonus_seat: self.final_bonus_seat,
            final_bonus_points: self.final_bonus_points,
            bag_count: self.bag.len(),
            move_time_limit_seconds: self.move_time_limit_seconds,
            turn_started_at: self.turn_started_at,
            participants: self
                .participants
                .iter()
                .map(|participant| ParticipantDto {
                    seat_number: participant.seat_number,
                    kind: participant.kind.clone(),
                    display_name: participant.display_name.clone(),
                    player_id: participant.player_id.clone(),
                    engine_id: participant.engine_id.clone(),
                    score: participant.score,
                    // Populated afterward, only by handlers where it's
                    // meaningful — see `attach_invitation_status` in app.rs
                    // and `ParticipantDto::invitation_status`'s doc comment.
                    invitation_status: None,
                    invited_email: participant.invited_email.clone(),
                    // Filled in afterward — see `stats::attach_current_ratings`
                    // (always, any status) and `stats::attach_rating_deltas`
                    // (only for a Finished game whose ending actually moved
                    // rating).
                    rating_before: None,
                    rating_after: None,
                    current_rating: None,
                    resigned: participant.resigned,
                })
                .collect(),
            board: board_to_dto(&self.state.board, &self.rules.alphabet),
            racks: self
                .participants
                .iter()
                .map(|participant| RackDto {
                    counts: participant.rack.counts.to_vec(),
                    blanks: participant.rack.blanks,
                })
                .collect(),
            moves: self
                .moves
                .iter()
                .map(|record| MoveRecordDto {
                    move_number: record.move_number,
                    seat_number: record.seat_number,
                    move_type: record.move_type.clone(),
                    main_word: record.main_word.clone(),
                    score_delta: record.score_delta,
                    positions: record.positions.clone(),
                    description: record.description.clone(),
                    elapsed_us: record.elapsed_us,
                })
                .collect(),
            messages: self
                .messages
                .iter()
                .map(|record| ChatMessageDto {
                    id: record.id.clone(),
                    player_id: record.player_id.clone(),
                    display_name: record.display_name.clone(),
                    body: record.body.clone(),
                    created_at: record.created_at,
                })
                .collect(),
        }
    }

    /// Posts one chat message. Rejects unless `player_id` currently holds a
    /// seat: the same `resolve_viewer_access` rule used for chat *viewing*
    /// governs *posting* too, so the two can't drift apart. Not gated on game
    /// status: players can still chat after a game finishes, and for the
    /// week until it's auto-expired. The seat's display name is the one
    /// recorded with the message.
    fn post_chat(&mut self, player_id: &str, body: String, now: i64) -> Result<(), ApplyError> {
        if !matches!(
            resolve_viewer_access(self, Some(player_id)),
            ViewerAccess::Participant { .. }
        ) {
            return Err(ApplyError::NotSeated);
        }
        let display_name = self
            .participants
            .iter()
            .find(|participant| participant.player_id.as_deref() == Some(player_id))
            .map(|participant| participant.display_name.clone())
            .ok_or(ApplyError::NotSeated)?;
        let body = body.trim().to_string();
        if body.is_empty() {
            return Err(ApplyError::ChatEmpty);
        }
        let length = body.chars().count();
        if length > MAX_CHAT_MESSAGE_LEN {
            return Err(ApplyError::ChatTooLong { length });
        }
        self.messages.push(ChatMessageRecord {
            id: uuid::Uuid::new_v4().to_string(),
            player_id: player_id.to_string(),
            display_name,
            body,
            created_at: now,
        });
        Ok(())
    }

    /// Plays a word. `elapsed_us` is the move's measured duration where the
    /// caller knows it (an engine's compute time); otherwise the human turn's
    /// wall clock from `turn_started_at`.
    fn place_move(
        &mut self,
        seat_number: u8,
        candidate: MoveCandidate,
        now: i64,
        elapsed_us: Option<u64>,
    ) -> Result<GameEvent, ApplyError> {
        self.ensure_active_turn(seat_number)?;
        let move_elapsed_us = elapsed_us.unwrap_or_else(|| self.turn_elapsed_us(now));
        let rules_engine = RulesEngine {
            rules: &self.rules,
            dictionary: rules_shared::dictionary_by_name(&self.rules.language)
                .expect("game rules should reference a known dictionary"),
        };
        let next_move_number = self.next_move_number();
        let participant = self
            .participants
            .get_mut(seat_number as usize)
            .ok_or(ApplyError::UnknownSeat { seat: seat_number })?;
        let validated = rules_engine
            .validate_game_move(&self.state, Some(&participant.rack), &candidate)
            .map_err(ApplyError::IllegalMove)?;

        // Taken from a copy, so a rack that no longer matches changes nothing.
        let mut rack = participant.rack;
        for placement in &candidate.tiles {
            if !rack.consume_tile(placement.tile) {
                return Err(ApplyError::RackMismatch);
            }
        }
        // The last step that can refuse: validation above and the placement
        // here agree, so a failure is a defect, not a refused move.
        rules_engine
            .apply_move_to_game(&mut self.state, &validated)
            .map_err(|error| ApplyError::Unknown(format!("{error:?}")))?;
        participant.rack = rack;

        participant.score += validated.score.total as i32;
        refill_rack(&mut participant.rack, &mut self.bag, self.rules.rack_size);
        let went_out = participant.rack.is_empty();
        let positions = candidate
            .tiles
            .iter()
            .map(|placement| match candidate.direction {
                Direction::Horizontal => PositionDto {
                    x: candidate.start.x + placement.offset,
                    y: candidate.start.y,
                },
                Direction::Vertical => PositionDto {
                    x: candidate.start.x,
                    y: candidate.start.y + placement.offset,
                },
            })
            .collect();
        self.moves.push(MoveRecord {
            move_number: next_move_number,
            seat_number,
            move_type: "place".to_string(),
            main_word: Some(validated.preview.main_word.clone()),
            score_delta: validated.score.total as i32,
            positions,
            description: format!(
                "{} played {} for {}",
                participant.display_name, validated.preview.main_word, validated.score.total
            ),
            elapsed_us: Some(move_elapsed_us),
        });
        self.consecutive_scoreless_turns = 0;
        let ended = if went_out {
            Some(self.finish_game(Some(seat_number), now))
        } else {
            self.advance_turn(now)
        };
        Ok(GameEvent::Placed {
            seat: seat_number,
            main_word: validated.preview.main_word.clone(),
            score: validated.score.total as i32,
            ended,
        })
    }

    fn pass_turn(
        &mut self,
        seat_number: u8,
        now: i64,
        elapsed_us: Option<u64>,
    ) -> Result<GameEvent, ApplyError> {
        self.ensure_active_turn(seat_number)?;
        let move_elapsed_us = elapsed_us.unwrap_or_else(|| self.turn_elapsed_us(now));
        let next_move_number = self.next_move_number();
        let participant = self
            .participants
            .get(seat_number as usize)
            .ok_or(ApplyError::UnknownSeat { seat: seat_number })?;
        self.moves.push(MoveRecord {
            move_number: next_move_number,
            seat_number,
            move_type: "pass".to_string(),
            main_word: None,
            score_delta: 0,
            positions: Vec::new(),
            description: format!("{} passed", participant.display_name),
            elapsed_us: Some(move_elapsed_us),
        });
        self.consecutive_scoreless_turns += 1;
        let ended = self.end_scoreless_turn(now);
        Ok(GameEvent::Passed {
            seat: seat_number,
            ended,
        })
    }

    /// What follows a pass or an exchange: the scoreless-turn limit ends the
    /// game, otherwise play moves on.
    fn end_scoreless_turn(&mut self, now: i64) -> Option<GameEnd> {
        if self.consecutive_scoreless_turns >= SCORELESS_TURN_LIMIT {
            Some(self.finish_game(None, now))
        } else {
            self.advance_turn(now)
        }
    }

    fn exchange_tiles(
        &mut self,
        seat_number: u8,
        tiles: Vec<Tile>,
        now: i64,
        elapsed_us: Option<u64>,
    ) -> Result<GameEvent, ApplyError> {
        self.ensure_active_turn(seat_number)?;
        let move_elapsed_us = elapsed_us.unwrap_or_else(|| self.turn_elapsed_us(now));
        if self.bag.len() < tiles.len() {
            return Err(ApplyError::BagTooSmall);
        }
        let next_move_number = self.next_move_number();
        let participant = self
            .participants
            .get_mut(seat_number as usize)
            .ok_or(ApplyError::UnknownSeat { seat: seat_number })?;

        // Taken from a copy, so a refused exchange leaves the rack as it was.
        let mut rack = participant.rack;
        for tile in &tiles {
            if !rack.consume_tile(*tile) {
                return Err(ApplyError::TilesNotInRack);
            }
        }
        participant.rack = rack;

        self.bag.extend(tiles.iter().copied().map(reset_blank_tile));
        shuffle_bag(&mut self.bag, self.random_seed ^ self.turn as u64);
        refill_rack(&mut participant.rack, &mut self.bag, self.rules.rack_size);

        self.moves.push(MoveRecord {
            move_number: next_move_number,
            seat_number,
            move_type: "exchange".to_string(),
            main_word: None,
            score_delta: 0,
            positions: Vec::new(),
            description: format!(
                "{} exchanged {} tiles",
                participant.display_name,
                tiles.len()
            ),
            elapsed_us: Some(move_elapsed_us),
        });
        self.consecutive_scoreless_turns += 1;
        let ended = self.end_scoreless_turn(now);
        Ok(GameEvent::Exchanged {
            seat: seat_number,
            count: tiles.len() as u8,
            ended,
        })
    }

    fn resign_seat(
        &mut self,
        seat_number: u8,
        now: i64,
        elapsed_us: Option<u64>,
    ) -> Result<GameEvent, ApplyError> {
        // A player may resign at any time, not only on their own turn — unlike
        // a scoring/pass/exchange move (which `ensure_active_turn` gates),
        // giving up doesn't require the turn. Same effect and `move_type`
        // ("resign") as before, so rating still treats it as a voluntary
        // resignation (distinct from the creator's `force_resign`). Ownership —
        // that the caller holds this seat — is the sender check, made before
        // `apply`.
        if self.status != GameStatus::Active {
            return Err(ApplyError::GameNotActiveToResign);
        }
        let participant = self
            .participants
            .get(seat_number as usize)
            .ok_or(ApplyError::UnknownSeat { seat: seat_number })?;
        if participant.resigned {
            return Err(ApplyError::SeatNotPlaying { seat: seat_number });
        }
        self.finish_via_resignation(seat_number, "resign", "resigned", now, elapsed_us)?;
        Ok(GameEvent::Resigned { seat: seat_number })
    }

    /// The game manager's override: removes a seat on behalf of a player
    /// who isn't necessarily on turn, so a creator dealing with a player
    /// who's gone quiet can act regardless of whose turn it currently
    /// is. Same effect otherwise: see `finish_via_resignation` — this seat
    /// drops out, everyone else keeps playing (the whole game only ends
    /// once at most one active seat remains).
    fn force_resign_seat(&mut self, seat_number: u8, now: i64) -> Result<GameEvent, ApplyError> {
        if self.status != GameStatus::Active {
            return Err(ApplyError::GameNotActiveToForceResign);
        }
        let participant = self
            .participants
            .get(seat_number as usize)
            .ok_or(ApplyError::UnknownSeat { seat: seat_number })?;
        if participant.player_id.as_deref() == self.creator_player_id.as_deref()
            && participant.player_id.is_some()
        {
            return Err(ApplyError::CreatorSeatProtected);
        }
        if participant.resigned {
            return Err(ApplyError::SeatNotPlaying { seat: seat_number });
        }
        self.finish_via_resignation(
            seat_number,
            "force_resign",
            "resigned (by the game creator)",
            now,
            None,
        )?;
        Ok(GameEvent::ForceResigned { seat: seat_number })
    }

    /// `move_type` is `"resign"` for a voluntary self-resignation or
    /// `"force_resign"` for the creator's override — distinct values so
    /// downstream code (rating: a win by force-resignation doesn't move
    /// rating, unlike a win by voluntary resignation) can tell them apart
    /// without parsing `reason`/`description` text.
    ///
    /// Removes just this one seat — the game only ends outright once
    /// `handle_seat_exit` finds at most one active seat left; with more
    /// than that still playing, this seat simply drops out and everyone
    /// else continues, matching a real multi-player table where one
    /// player quitting shouldn't end the game for the rest.
    /// Return a departing seat's tiles to the bag.
    ///
    /// A seat that leaves mid-game — resigned, force-resigned, or retired for
    /// exceeding the move time limit — used to keep its rack, taking those
    /// tiles out of play. In a two-player game the game ends immediately and
    /// nobody notices; with three or more, the survivors play on against a bag
    /// quietly missing up to a full rack, possibly including a blank or the Q.
    /// That distorts every subsequent draw and brings the endgame forward.
    ///
    /// It also fixes a second bug without touching it. `finish_game` loops
    /// over *all* participants, resigned included, so a stranded rack was
    /// deducted from the resigner's score and added to the going-out player's
    /// bonus — for a seat that had left the game. An empty rack scores zero,
    /// so that loop becomes harmless rather than needing a `!resigned` filter.
    /// The invariant to rely on: **a seat that has left holds no tiles.**
    ///
    /// Shuffled after returning, like `exchange` does. Appending without
    /// shuffling would make the returned tiles the last ones drawn, which is
    /// predictable in a way the rest of the bag is not.
    fn return_rack_to_bag(&mut self, seat_number: u8) {
        let Some(participant) = self.participants.get_mut(seat_number as usize) else {
            return;
        };
        let rack = participant.rack;
        participant.rack = Rack::default();

        for (index, count) in rack.counts.iter().enumerate() {
            for _ in 0..*count {
                self.bag.push(Tile::Letter(Letter(index as u8)));
            }
        }
        // A rack blank is already unassigned — a blank only acquires a letter
        // when it is played — so there is nothing to reset here, unlike
        // `exchange`, which takes tiles that may have been assigned.
        for _ in 0..rack.blanks {
            self.bag.push(Tile::Blank { acting_as: None });
        }

        shuffle_bag(&mut self.bag, self.random_seed ^ self.turn as u64);
    }

    fn finish_via_resignation(
        &mut self,
        seat_number: u8,
        move_type: &str,
        reason: &str,
        now: i64,
        elapsed_us: Option<u64>,
    ) -> Result<Option<GameEnd>, ApplyError> {
        let next_move_number = self.next_move_number();
        let participant = self
            .participants
            .get_mut(seat_number as usize)
            .ok_or(ApplyError::UnknownSeat { seat: seat_number })?;
        participant.resigned = true;
        let description = format!("{} {reason}", participant.display_name);
        self.return_rack_to_bag(seat_number);
        self.moves.push(MoveRecord {
            move_number: next_move_number,
            seat_number,
            move_type: move_type.to_string(),
            main_word: None,
            score_delta: 0,
            positions: Vec::new(),
            description,
            elapsed_us,
        });
        Ok(self.handle_seat_exit(seat_number, now))
    }

    /// The admin cleanup tool's own ending path (`admin_force_end_game` in
    /// `app/admin.rs`, as `SystemMessage::AdminForceEnd`) — for abandoned/stuck games, bypassing normal win/resign/
    /// timeout logic entirely (no `winner_seat`, no `resigned` flag, can
    /// even apply to a `Waiting` game with unclaimed seats). Pushes a
    /// terminal move so downstream code can tell this ending apart from
    /// every other kind — specifically, rating: an admin force-end
    /// shouldn't move anyone's ELO, same reasoning as a timeout or a
    /// creator-forced resignation not moving it either.
    /// Rejects a game that has already ended, for the same reason `abort`
    /// does: `Finished` and `Aborted` mean genuinely different things (a
    /// played-out result vs. no result at all), and silently overwriting
    /// either with a fresh `Finished` would rewrite history — turning an
    /// abort into an apparent real ending, or stacking a second
    /// `admin_force_end` record onto a game that needed no intervention.
    /// The guard is what makes the command idempotent-by-refusal rather
    /// than destructive on a mistyped id.
    fn admin_force_finish(&mut self, now: i64) -> Result<GameEvent, ApplyError> {
        if self.status == GameStatus::Finished || self.status == GameStatus::Aborted {
            return Err(ApplyError::GameOver);
        }
        let next_move_number = self.next_move_number();
        self.moves.push(MoveRecord {
            move_number: next_move_number,
            seat_number: self.current_seat,
            move_type: "admin_force_end".to_string(),
            main_word: None,
            score_delta: 0,
            positions: Vec::new(),
            description: "Game force-ended by admin".to_string(),
            elapsed_us: None,
        });
        self.end_game(GameStatus::Finished, now);
        Ok(GameEvent::Finished { winner: None })
    }

    /// The creator's "abort" — cancels the whole game at once, conceptually
    /// force-resigning every seat still in play. Unlike `force_resign` (which
    /// runs the last-seat-standing win logic via `handle_seat_exit`), an abort
    /// has no winner and settles no ratings: it lands in its own terminal
    /// `Aborted` state, distinct from a played-out `Finished`. Allowed from
    /// `Waiting` (cancel before it starts) or `Active`; a game that's already
    /// terminal is rejected so an abort can't overwrite a real result.
    fn abort_game(&mut self, now: i64) -> Result<GameEvent, ApplyError> {
        if self.status == GameStatus::Finished || self.status == GameStatus::Aborted {
            return Err(ApplyError::GameOver);
        }
        for participant in &mut self.participants {
            participant.resigned = true;
        }
        let next_move_number = self.next_move_number();
        self.moves.push(MoveRecord {
            move_number: next_move_number,
            seat_number: self.current_seat,
            move_type: "abort".to_string(),
            main_word: None,
            score_delta: 0,
            positions: Vec::new(),
            description: "Game aborted by the creator".to_string(),
            elapsed_us: None,
        });
        self.end_game(GameStatus::Aborted, now);
        Ok(GameEvent::Aborted)
    }

    /// Hides a finished game from one seat's player — a purely per-viewer
    /// display concern (see `ParticipantState::removed_by_player`), not a
    /// deletion: the game keeps playing for/existing to everyone else, and
    /// still expires normally via the existing 7-day auto-delete regardless
    /// of who's removed it. Only offered for games that are over, matching
    /// the UI's "Remove" button.
    ///
    /// "Over" means `Finished` **or** `Aborted`. This used to accept only
    /// `Finished`, while the games panel offered the button for both — so
    /// Remove on an aborted game failed with a message contradicting the
    /// button that had just been clicked. An aborted game is exactly the
    /// kind you most want out of your list: it has no result and will never
    /// gain one.
    pub fn remove_for_player(&mut self, player_id: &str) -> Result<(), Refusal> {
        if !matches!(self.status, GameStatus::Finished | GameStatus::Aborted) {
            return Err(Refusal::new(
                Reason::GameNotOver,
                "Only games that are over can be removed",
            ));
        }
        // A seated caller (including a creator who also claimed a seat,
        // e.g. the "vs Engine"/"Play Friend" presets) has their own seat to
        // carry the flag, checked first same as `resolve_viewer_access`
        // preferring `Participant` over `Creator`. Only an unseated
        // creator (e.g. watching an Engine vs Engine game) falls through to
        // the game-level flag, since they have no seat of their own.
        if let Some(participant) = self
            .participants
            .iter_mut()
            .find(|participant| participant.player_id.as_deref() == Some(player_id))
        {
            participant.removed_by_player = true;
            self.mark_changed();
            return Ok(());
        }
        if self.creator_player_id.as_deref() == Some(player_id) {
            self.removed_by_creator = true;
            self.mark_changed();
            return Ok(());
        }
        Err(Refusal::new(
            Reason::NotParticipant,
            "You are not a participant in this game",
        ))
    }

    /// The seat on turn and the turn it is, where the game is under way and
    /// an engine holds that seat: what `run_engine_turn` checks again under
    /// the game's write lock before it applies what the engine chose.
    pub fn engine_on_turn(&self) -> Option<(u8, i64)> {
        if self.status != GameStatus::Active {
            return None;
        }
        let current = self.participants.get(self.current_seat as usize)?;
        (current.kind == SeatKind::Engine).then_some((self.current_seat, self.turn))
    }

    /// What a search needs, copied out of the game so the search holds no
    /// lock on it: `None` where no engine is on turn.
    pub fn engine_job(&self, engines: &EngineRegistry) -> Result<Option<Box<EngineJob>>, Refusal> {
        if self.engine_on_turn().is_none() {
            return Ok(None);
        }
        let current = self
            .participants
            .get(self.current_seat as usize)
            .ok_or_else(|| {
                Refusal::defect(Reason::Internal, "the current seat is not in the game")
            })?;
        let engine_id = current.engine_id.clone().ok_or_else(|| {
            Refusal::defect(Reason::EngineFailed, "an engine seat has no engine id")
        })?;
        let engine = engines.find(&engine_id).ok_or_else(|| {
            Refusal::defect(Reason::EngineFailed, format!("unknown engine {engine_id}"))
        })?;
        if !engine
            .metadata()
            .supported_variants
            .iter()
            .any(|variant| variant == &self.variant)
        {
            return Err(Refusal::defect(
                Reason::EngineFailed,
                format!(
                    "engine {engine_id} does not support the {} variant",
                    self.variant
                ),
            ));
        }
        Ok(Some(Box::new(EngineJob {
            engine,
            engine_id,
            seat: self.current_seat,
            turn: self.turn,
            sender: current.player_id.clone().map(PlayerId),
            rack: current.rack,
            state: self.state.clone(),
            rules: self.rules.clone(),
        })))
    }

    /// One engine turn for a caller that owns the game outright, with no lock
    /// to release: the same job, permit, search and apply the server's
    /// `run_engine_turn` makes, in one call. The benchmark times it. Returns
    /// whether an engine took its turn.
    pub async fn play_engine_turn(
        &mut self,
        engines: &EngineRegistry,
        engine_limit: &Arc<tokio::sync::Semaphore>,
        engine_timeout: Duration,
    ) -> Result<bool, Refusal> {
        let Some(job) = self.engine_job(engines)? else {
            return Ok(false);
        };
        let permit = engine_limit.clone().acquire_owned().await.map_err(|_| {
            Refusal::defect(Reason::EngineFailed, "the engine limit has been closed")
        })?;
        let outcome = search_engine(&job, permit, engine_timeout).await?;
        self.apply_engine_outcome(&job, outcome)?;
        Ok(true)
    }

    /// Applies what an engine chose, through `apply`, as a `GameMessage`
    /// exactly like a human client's, so the server stays authoritative over
    /// engine-originated moves as much as human ones. A search that overran
    /// its budget auto-passes the seat rather than stalling the game. The
    /// caller holds the game's write lock and has checked, under it, that the
    /// same engine is still on the same turn.
    pub fn apply_engine_outcome(
        &mut self,
        job: &EngineJob,
        outcome: EngineOutcome,
    ) -> Result<(), Refusal> {
        let (message, compute_us) = match outcome {
            EngineOutcome::Overran {
                budget_ms,
                compute_us,
            } => {
                tracing::warn!(
                    game_id = %self.id,
                    engine_id = job.engine_id,
                    seat_number = job.seat,
                    budget_ms,
                    "engine exceeded its move budget; auto-passing"
                );
                (GameMessage::Pass { seat: job.seat }, compute_us)
            }
            EngineOutcome::Chose { action, compute_us } => (
                match action {
                    EngineAction::Place(candidate) => GameMessage::Place {
                        seat: job.seat,
                        candidate,
                    },
                    EngineAction::Pass => GameMessage::Pass { seat: job.seat },
                    EngineAction::Exchange(tiles) => GameMessage::Exchange {
                        seat: job.seat,
                        tiles,
                    },
                    EngineAction::Resign => GameMessage::Resign { seat: job.seat },
                },
                compute_us,
            ),
        };
        self.apply_measured(
            GameCommand::sent_by(job.sender.clone(), message),
            now_unix_seconds(),
            Some(compute_us),
        )?;
        Ok(())
    }

    /// Ends the game via the standard endgame scoring adjustment: every
    /// participant's score is reduced by the value of the tiles left on
    /// their rack, and if `goer_out` went out (emptied their rack while
    /// tiles remained for everyone else), they additionally receive the sum
    /// of every other rack's value. `goer_out` is `None` when the game ends
    /// by a scoreless-turn streak instead, in which case only the
    /// deductions apply.
    fn finish_game(&mut self, goer_out: Option<u8>, now: i64) -> GameEnd {
        let letter_values = self.rules.letter_values;
        let rack_value = |rack: &Rack| -> i32 {
            rack.counts
                .iter()
                .zip(letter_values.iter())
                .map(|(&count, &value)| count as i32 * value as i32)
                .sum::<i32>()
        };

        let mut opponents_total = 0i32;
        let mut adjustments = Vec::new();
        for participant in &mut self.participants {
            let value = rack_value(&participant.rack);
            if Some(participant.seat_number) != goer_out {
                opponents_total += value;
            }
            participant.score -= value;
            adjustments.push((participant.seat_number, -value));
        }
        if let Some(seat) = goer_out {
            if let Some(participant) = self
                .participants
                .iter_mut()
                .find(|participant| participant.seat_number == seat)
            {
                participant.score += opponents_total;
            }
            if let Some((_, delta)) = adjustments.iter_mut().find(|(s, _)| *s == seat) {
                *delta += opponents_total;
            }
            self.final_bonus_seat = Some(seat);
            self.final_bonus_points = Some(opponents_total);
        }

        self.end_game(GameStatus::Finished, now);
        self.winner_seat = self.compute_winner_seat();
        GameEnd {
            winner: self.winner_seat,
            adjustments: adjustments
                .into_iter()
                .filter(|(_, delta)| *delta != 0)
                .map(|(seat, score_delta)| api::game::RackAdjustmentDto { seat, score_delta })
                .collect(),
        }
    }

    /// Only among seats that were still active when the game ended — a
    /// seat that already resigned/timed out/was force-resigned earlier in
    /// this same game has a score frozen from whenever it left, which
    /// must never win purely because a plain unfiltered `max` happened to
    /// land on it (reachable the moment a game can continue with some
    /// seats already exited, see `handle_seat_exit`).
    fn compute_winner_seat(&self) -> Option<u8> {
        let max_score = self
            .participants
            .iter()
            .filter(|p| !p.resigned)
            .map(|p| p.score)
            .max()?;
        let mut leaders = self
            .participants
            .iter()
            .filter(|participant| !participant.resigned && participant.score == max_score);
        let first = leaders.next()?;
        if leaders.next().is_some() {
            None
        } else {
            Some(first.seat_number)
        }
    }

    /// Checked before finding a next seat, not after — once a game can
    /// accumulate exits from several individual resignations/timeouts
    /// across its own history (see `handle_seat_exit`), a plain "advance
    /// to current+1" would loop forever hunting for an active seat if at
    /// most one remains. Also used directly by `handle_seat_exit`, which
    /// needs the identical check outside of a turn-advance (a
    /// force-resignation targeting a seat that isn't on turn still needs
    /// to end the game immediately if it was the second-to-last active
    /// seat, without otherwise touching whose turn it is).
    fn finish_if_one_or_fewer_active(&mut self, now: i64) -> Option<GameEnd> {
        if self.participants.iter().filter(|p| !p.resigned).count() > 1 {
            return None;
        }
        self.end_game(GameStatus::Finished, now);
        self.winner_seat = self
            .participants
            .iter()
            .find(|participant| !participant.resigned)
            .map(|participant| participant.seat_number);
        Some(GameEnd {
            winner: self.winner_seat,
            adjustments: Vec::new(),
        })
    }

    /// Moves play to the next active seat, or ends the game where at most one
    /// is left. Returns the end it caused, if any.
    fn advance_turn(&mut self, now: i64) -> Option<GameEnd> {
        if self.status == GameStatus::Finished {
            return None;
        }
        if let Some(end) = self.finish_if_one_or_fewer_active(now) {
            return Some(end);
        }

        let seat_count = self.participants.len();
        let mut next_seat = (self.current_seat as usize + 1) % seat_count;
        while self.participants[next_seat].resigned {
            next_seat = (next_seat + 1) % seat_count;
        }
        self.current_seat = next_seat as u8;
        self.turn += 1;
        self.turn_started_at = now;
        None
    }

    /// Applies the turn-order consequence of a seat leaving the game
    /// (resignation, force-resignation, or a move timeout) — called after
    /// `participant.resigned` has already been set to `true` for
    /// `seat_number`. If this leaves at most one active seat, the game
    /// ends now. Otherwise, only if it was `seat_number`'s own turn does
    /// play move on (like a pass, via `advance_turn`) — a force-
    /// resignation targeting a seat that wasn't on turn leaves the
    /// current turn undisturbed, matching how `force_resign` already
    /// works today (it can target any seat regardless of whose turn it
    /// is).
    fn handle_seat_exit(&mut self, seat_number: u8, now: i64) -> Option<GameEnd> {
        if let Some(end) = self.finish_if_one_or_fewer_active(now) {
            return Some(end);
        }
        if seat_number == self.current_seat {
            return self.advance_turn(now);
        }
        None
    }
}

/// One engine search, copied out of a game: the engine, the position and the
/// seat it plays for.
pub struct EngineJob {
    engine: Arc<dyn GameEngine>,
    engine_id: String,
    /// The seat the engine plays.
    pub seat: u8,
    /// The game's turn when the job was taken, to see it is still current.
    pub turn: i64,
    sender: Option<PlayerId>,
    rack: Rack,
    state: GameState,
    rules: VariantRules,
}

/// What a search came to.
pub enum EngineOutcome {
    Chose {
        action: EngineAction,
        compute_us: u64,
    },
    /// The engine had not answered within its budget.
    Overran { budget_ms: u64, compute_us: u64 },
}

/// Runs the search on the blocking pool, holding `permit` of `engine_limit`
/// (D62) until the engine returns, not until the time runs out: a search that
/// overran and cannot be cancelled still counts. `engine_timeout` starts here,
/// once the permit is held, so a search that queued for it lost none of its
/// time. **No lock on any game is held by this function or its caller**
/// (71-03, *How the version uses Tokio*): the caller took the permit before it
/// locked anything, and locks the game again afterwards.
pub async fn search_engine(
    job: &EngineJob,
    permit: tokio::sync::OwnedSemaphorePermit,
    engine_timeout: Duration,
) -> Result<EngineOutcome, Refusal> {
    let engine = job.engine.clone();
    // Boxed: a position is large, and this future is held across awaits.
    let state_snapshot = Box::new(job.state.clone());
    let rules_snapshot = Box::new(job.rules.clone());
    let rack = job.rack;
    let seat_number = job.seat;
    let time_budget_ms = engine_timeout.as_millis() as u64;
    let compute_start = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        engine_timeout,
        tokio::task::spawn_blocking(move || {
            // Held until the engine returns, however long that is.
            let _permit = permit;
            engine.choose_action(EngineRequest {
                state: &state_snapshot,
                seat_number,
                rack: &rack,
                rules: &rules_snapshot,
                time_budget_ms: Some(time_budget_ms),
                // The as-is call is bounded by the timeout above, not
                // asked to stop; WP A's bot sets this.
                stop: &std::sync::atomic::AtomicBool::new(false),
            })
        }),
    )
    .await;
    // The engine's actual compute time, which excludes the
    // ENGINE_TURN_BROADCAST_DELAY pacing sleep (run later, in
    // `run_engine_turns`). It is the move's `elapsed_us`, in place of the
    // coarse turn duration a human's move records.
    let compute_us = compute_start.elapsed().as_micros() as u64;
    match outcome {
        Ok(Ok(response)) => Ok(EngineOutcome::Chose {
            action: response.action,
            compute_us,
        }),
        Ok(Err(join_error)) => Err(Refusal::defect(
            Reason::EngineFailed,
            format!(
                "engine {} panicked while choosing a move: {join_error}",
                job.engine_id
            ),
        )),
        Err(_elapsed) => Ok(EngineOutcome::Overran {
            budget_ms: time_budget_ms,
            compute_us,
        }),
    }
}

/// Deserialize an `i64` that may appear as either a JSON number or a JSON
/// string of digits. Timestamps inside `snapshot_json` (this crate's
/// `turn_started_at` and `ChatMessageRecord.created_at`) were stored as
/// strings before they became `i64`, so this lets a game snapshot written by
/// the old code still load, converting on the fly — the same forward-compat
/// technique used for reshaped persisted fields elsewhere. The next `save`
/// re-serializes it as a plain number.
pub(crate) fn deserialize_i64_flexible<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum NumOrStr {
        Num(i64),
        Str(String),
    }
    match NumOrStr::deserialize(deserializer)? {
        NumOrStr::Num(n) => Ok(n),
        NumOrStr::Str(s) => s.parse().map_err(serde::de::Error::custom),
    }
}

/// Seconds since the Unix epoch as an `i64` — the single timestamp source
/// for the whole crate (there used to be a `now_iso` twin returning the same
/// value as a `String`; timestamps are integers everywhere now). `i64`
/// matches SQLite's native integer type and the signed `time_t` convention.
pub(crate) fn now_unix_seconds() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before epoch")
        .as_secs() as i64
}

fn build_bag(rules: &VariantRules) -> Vec<Tile> {
    let mut bag = Vec::new();
    for (index, count) in rules.tile_distribution.iter().copied().enumerate() {
        for _ in 0..count {
            bag.push(Tile::Letter(Letter::from(index as u8)));
        }
    }
    for _ in 0..rules.blank_tiles {
        bag.push(Tile::Blank { acting_as: None });
    }
    bag
}

fn shuffle_bag(bag: &mut [Tile], seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    for index in (1..bag.len()).rev() {
        let swap_index = rng.gen_range(0..=index);
        bag.swap(index, swap_index);
    }
}

fn refill_rack(rack: &mut Rack, bag: &mut Vec<Tile>, rack_size: u8) {
    while rack.count() < rack_size && !bag.is_empty() {
        let tile = bag.pop().expect("checked non-empty bag");
        match tile {
            Tile::Letter(letter) => rack.add_letter(letter),
            Tile::Blank { .. } => rack.blanks += 1,
        }
    }
}

fn reset_blank_tile(tile: Tile) -> Tile {
    match tile {
        Tile::Blank { .. } => Tile::Blank { acting_as: None },
        Tile::Letter(letter) => Tile::Letter(letter),
    }
}

fn board_to_dto(board: &BoardState, alphabet: &Alphabet) -> Vec<BoardCellDto> {
    board
        .cells
        .iter()
        .map(|cell| match cell {
            BoardCell::Empty(empty) => BoardCellDto {
                premium: premium_to_dto(empty.premium),
                letter: None,
                is_blank: false,
            },
            BoardCell::Filled(FilledCell { letter, is_blank }) => BoardCellDto {
                premium: PremiumDto::Blank,
                letter: Some(to_dto_letter(*letter, alphabet)),
                is_blank: *is_blank,
            },
        })
        .collect()
}

pub fn board_from_dto(cells: &[BoardCellDto], alphabet: &Alphabet) -> Result<BoardState, Refusal> {
    if cells.len() != BoardState::WIDTH * BoardState::HEIGHT {
        return Err(refusal!(
            Reason::MoveRefused,
            "Expected {} board cells, got {}",
            BoardState::WIDTH * BoardState::HEIGHT,
            cells.len()
        ));
    }

    let mut board = BoardState::default();
    for (index, cell) in cells.iter().enumerate() {
        let x = (index % BoardState::WIDTH) as u8;
        let y = (index / BoardState::WIDTH) as u8;
        let pos = rules_shared::Position::new(x, y);
        let board_cell = match &cell.letter {
            Some(letter) => BoardCell::Filled(FilledCell {
                // Persisted by this server from the game's own rules, so a
                // letter outside the alphabet here is a broken snapshot, not
                // a caller's input.
                letter: to_rules_letter(letter, alphabet)
                    .expect("a persisted board letter belongs to the game's alphabet"),
                is_blank: cell.is_blank,
            }),
            None => BoardCell::Empty(rules_shared::EmptyCell {
                premium: premium_from_dto(cell.premium.clone()),
            }),
        };
        board.set(pos, board_cell);
    }

    Ok(board)
}

fn premium_to_dto(premium: rules_shared::Premium) -> PremiumDto {
    match premium {
        rules_shared::Premium::Blank => PremiumDto::Blank,
        rules_shared::Premium::DoubleLetter => PremiumDto::DoubleLetter,
        rules_shared::Premium::TripleLetter => PremiumDto::TripleLetter,
        rules_shared::Premium::DoubleWord => PremiumDto::DoubleWord,
        rules_shared::Premium::TripleWord => PremiumDto::TripleWord,
    }
}

fn premium_from_dto(premium: PremiumDto) -> rules_shared::Premium {
    match premium {
        PremiumDto::Blank => rules_shared::Premium::Blank,
        PremiumDto::DoubleLetter => rules_shared::Premium::DoubleLetter,
        PremiumDto::TripleLetter => rules_shared::Premium::TripleLetter,
        PremiumDto::DoubleWord => rules_shared::Premium::DoubleWord,
        PremiumDto::TripleWord => rules_shared::Premium::TripleWord,
    }
}

/// Turns a move as it arrives on the wire into the rules engine's own types,
/// refusing any value the engine could not index with. This is the one place
/// a move enters, so it is where the contract is held: the rules engine's
/// own checks stay as a second line, but it should never see input the board
/// or the alphabet cannot address. The message is what the caller reads, so
/// each names the value that was out of range.
pub fn move_candidate_from_dto(
    candidate: MoveCandidateDto,
    rules: &VariantRules,
) -> Result<MoveCandidate, Refusal> {
    let start = candidate.start;
    if start.x >= rules.width || start.y >= rules.height {
        return Err(refusal!(
            Reason::MoveRefused,
            "Start square ({}, {}) is outside the {}x{} board",
            start.x,
            start.y,
            rules.width,
            rules.height
        ));
    }
    let direction = match candidate.direction {
        DirectionDto::Horizontal => Direction::Horizontal,
        DirectionDto::Vertical => Direction::Vertical,
    };
    if candidate.tiles.is_empty() {
        return Err(Refusal::new(
            Reason::MoveRefused,
            "A move must place at least one tile",
        ));
    }
    if candidate.tiles.len() > rules.rack_size as usize {
        return Err(refusal!(
            Reason::MoveRefused,
            "A move places at most {} tiles, not {}",
            rules.rack_size,
            candidate.tiles.len()
        ));
    }
    let (along, limit) = match direction {
        Direction::Horizontal => (start.x, rules.width),
        Direction::Vertical => (start.y, rules.height),
    };
    let mut tiles = Vec::with_capacity(candidate.tiles.len());
    for placement in candidate.tiles {
        let within_board = along
            .checked_add(placement.offset)
            .is_some_and(|end| end < limit);
        if !within_board {
            return Err(refusal!(
                Reason::MoveRefused,
                "Offset {} from ({}, {}) runs off the board",
                placement.offset,
                start.x,
                start.y
            ));
        }
        let tile = tile_from_dto(placement.tile, &rules.alphabet)?;
        if matches!(tile, Tile::Blank { acting_as: None }) {
            return Err(Refusal::new(
                Reason::MoveRefused,
                "A blank must say which letter it stands for",
            ));
        }
        tiles.push(TilePlacement {
            offset: placement.offset,
            tile,
        });
    }
    Ok(MoveCandidate {
        start: PositionDtoToRules::convert(start),
        direction,
        tiles,
    })
}

pub fn move_candidate_to_dto(candidate: &MoveCandidate, alphabet: &Alphabet) -> MoveCandidateDto {
    MoveCandidateDto {
        start: PositionDto {
            x: candidate.start.x,
            y: candidate.start.y,
        },
        direction: match candidate.direction {
            Direction::Horizontal => DirectionDto::Horizontal,
            Direction::Vertical => DirectionDto::Vertical,
        },
        tiles: candidate
            .tiles
            .iter()
            .map(|placement| TilePlacementDto {
                offset: placement.offset,
                tile: tile_to_dto(placement.tile, alphabet),
            })
            .collect(),
    }
}

/// `rules_shared::Letter::from(char)`/`Letter::as_char()` are raw
/// ASCII-offset arithmetic — only correct for the standard Latin alphabet,
/// wrong for Ä/Ö/Ü (or any letter past index 25), and can't represent a
/// digraph tile (Spanish's CH/LL/RR) at all, since it's two characters.
/// Every tile/board letter crossing this boundary belongs to the game's
/// own `VariantRules.alphabet`.
///
/// A letter from the wire is the caller's, and a caller is not bound to send
/// what our own client would, so one outside the alphabet is refused rather
/// than assumed away. (Until it was, it was an `expect`, and a panic here
/// happened under the game's lock.)
fn to_rules_letter(s: &str, alphabet: &Alphabet) -> Result<Letter, Refusal> {
    alphabet.to_letter(s).ok_or_else(|| {
        refusal!(
            Reason::MoveRefused,
            "'{s}' is not a letter in this game's alphabet"
        )
    })
}

fn to_dto_letter(letter: Letter, alphabet: &Alphabet) -> String {
    alphabet
        .to_grapheme(letter)
        .expect("tile letter should belong to the game's alphabet")
        .to_string()
}

pub fn tile_from_dto(tile: TileDto, alphabet: &Alphabet) -> Result<Tile, Refusal> {
    Ok(match tile {
        TileDto::Letter { letter } => Tile::Letter(to_rules_letter(&letter, alphabet)?),
        TileDto::Blank { acting_as } => Tile::Blank {
            acting_as: acting_as
                .map(|letter| to_rules_letter(&letter, alphabet))
                .transpose()?,
        },
    })
}

pub fn tile_to_dto(tile: Tile, alphabet: &Alphabet) -> TileDto {
    match tile {
        Tile::Letter(letter) => TileDto::Letter {
            letter: to_dto_letter(letter, alphabet),
        },
        Tile::Blank { acting_as } => TileDto::Blank {
            acting_as: acting_as.map(|letter| to_dto_letter(letter, alphabet)),
        },
    }
}

fn engine_profile_from_metadata(metadata: &EngineMetadata) -> EngineProfileDto {
    EngineProfileDto {
        id: metadata.id.clone(),
        name: metadata.name.clone(),
        version: metadata.version.clone(),
        author: metadata.author.clone(),
        description: metadata.description.clone(),
        supports_timed_play: metadata.capabilities.supports_timed_play,
        supports_analysis: metadata.capabilities.supports_analysis,
        supports_ranking: metadata.capabilities.supports_ranking,
    }
}

struct PositionDtoToRules;

impl PositionDtoToRules {
    fn convert(position: PositionDto) -> rules_shared::Position {
        rules_shared::Position::new(position.x, position.y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test's clock: a fixed second, so a turn's age is arithmetic.
    const NOW: i64 = 1_800_000_000;

    fn send(game: &mut GameSession, message: GameMessage) -> Result<Applied, ApplyError> {
        game.apply(GameCommand::player(message), NOW)
    }

    fn start(game: &mut GameSession) {
        send(game, GameMessage::Start).expect("a waiting game starts");
    }

    fn chat(game: &mut GameSession, player: &str, body: &str) -> Result<Applied, ApplyError> {
        game.apply(
            GameCommand::sent_by(
                Some(PlayerId(player.to_string())),
                GameMessage::ChatPosted {
                    body: body.to_string(),
                },
            ),
            NOW,
        )
    }

    #[test]
    fn flexible_i64_deserializes_from_a_number_or_a_digit_string() {
        #[derive(serde::Deserialize)]
        struct Wrap {
            #[serde(deserialize_with = "deserialize_i64_flexible")]
            t: i64,
        }
        let from_number: Wrap = serde_json::from_str(r#"{"t":1780000000}"#).unwrap();
        assert_eq!(from_number.t, 1_780_000_000);
        let from_string: Wrap = serde_json::from_str(r#"{"t":"1780000000"}"#).unwrap();
        assert_eq!(from_string.t, 1_780_000_000);
    }

    #[test]
    fn chat_message_record_loads_a_pre_integer_string_timestamp() {
        // A snapshot written before timestamps became i64 stored created_at as
        // a string; it must still deserialize (converting to i64) so old games
        // load without a wipe.
        let json = r#"{"id":"m1","player_id":"p1","display_name":"Alice","body":"hi","created_at":"1780000000"}"#;
        let record: ChatMessageRecord = serde_json::from_str(json).unwrap();
        assert_eq!(record.created_at, 1_780_000_000);
    }

    fn participant(seat_number: u8, kind: SeatKind, player_id: Option<&str>) -> ParticipantState {
        ParticipantState {
            seat_number,
            kind,
            display_name: format!("Seat {seat_number}"),
            player_id: player_id.map(str::to_string),
            engine_id: None,
            score: 0,
            rack: Rack::default(),
            resigned: false,
            removed_by_player: false,
            invited_email: None,
            reminder_sent_turn: None,
        }
    }

    /// Three seats, because the tile-return bug is invisible with two: the
    /// game ends the moment one of them leaves, so a stranded rack never
    /// affects a later draw.
    fn three_human_game() -> GameSession {
        GameSession::new(
            "game-3".to_string(),
            vec![
                participant(0, SeatKind::Human, Some("alice")),
                participant(1, SeatKind::Human, Some("bob")),
                participant(2, SeatKind::Human, Some("carol")),
            ],
            Some("alice".to_string()),
            42,
            VariantRules::official(),
            3600,
        )
    }

    fn two_human_game(creator_player_id: Option<&str>) -> GameSession {
        GameSession::new(
            "game-1".to_string(),
            vec![
                participant(0, SeatKind::Human, Some("alice")),
                participant(1, SeatKind::Human, Some("bob")),
            ],
            creator_player_id.map(str::to_string),
            42,
            VariantRules::official(),
            3600,
        )
    }

    #[test]
    fn resolve_viewer_access_prefers_participant_over_creator() {
        // Alice both created the game and claimed seat 0 (the common "vs
        // Engine"/"Play Friend" preset case) — must resolve to the
        // strictly more-permissive `Participant`, not `Creator`.
        let game = two_human_game(Some("alice"));
        assert_eq!(
            resolve_viewer_access(&game, Some("alice")),
            ViewerAccess::Participant { seat_number: 0 }
        );
    }

    #[test]
    fn resolve_viewer_access_recognizes_an_unseated_creator() {
        let game = two_human_game(Some("carol"));
        assert_eq!(
            resolve_viewer_access(&game, Some("carol")),
            ViewerAccess::Creator
        );
    }

    #[test]
    fn resolve_viewer_access_recognizes_a_seated_non_creator() {
        let game = two_human_game(Some("carol"));
        assert_eq!(
            resolve_viewer_access(&game, Some("bob")),
            ViewerAccess::Participant { seat_number: 1 }
        );
    }

    #[test]
    fn resolve_viewer_access_rejects_an_unrelated_logged_in_player() {
        let game = two_human_game(Some("carol"));
        assert_eq!(
            resolve_viewer_access(&game, Some("mallory")),
            ViewerAccess::Rejected
        );
    }

    #[test]
    fn resolve_viewer_access_rejects_anyone_not_logged_in() {
        let game = two_human_game(Some("carol"));
        assert_eq!(resolve_viewer_access(&game, None), ViewerAccess::Rejected);
    }

    #[test]
    fn redact_game_state_creator_tier_hides_every_rack_and_all_chat() {
        let mut game = two_human_game(Some("carol"));
        game.participants[0].rack.counts[0] = 3;
        game.messages.push(ChatMessageRecord {
            id: "m1".to_string(),
            player_id: "alice".to_string(),
            display_name: "Alice".to_string(),
            body: "hi".to_string(),
            created_at: 0,
        });
        let dto = redact_game_state(game.to_dto(), &ViewerAccess::Creator);
        assert!(dto.racks.iter().all(|rack| rack.counts.is_empty()));
        assert!(dto.messages.is_empty());
    }

    #[test]
    fn redact_game_state_participant_tier_keeps_only_their_own_rack() {
        let mut game = two_human_game(Some("carol"));
        game.participants[0].rack.counts[0] = 3;
        game.participants[1].rack.counts[1] = 5;
        game.messages.push(ChatMessageRecord {
            id: "m1".to_string(),
            player_id: "alice".to_string(),
            display_name: "Alice".to_string(),
            body: "hi".to_string(),
            created_at: 0,
        });
        let dto = redact_game_state(game.to_dto(), &ViewerAccess::Participant { seat_number: 0 });
        // Seat 0 (this viewer) keeps their own rack contents...
        assert_eq!(dto.racks[0].counts[0], 3);
        // ...but seat 1's rack — the opponent's tiles — is redacted, not
        // leaked. This is the direct regression test for the original
        // finding: every seat's rack used to travel unconditionally.
        assert!(dto.racks[1].counts.is_empty());
        assert_eq!(dto.messages.len(), 1);
    }

    #[test]
    fn post_chat_message_rejects_a_non_seated_player() {
        let mut game = two_human_game(Some("carol"));
        let result = chat(&mut game, "mallory", "hi");
        assert!(result.is_err());
        assert!(game.messages.is_empty());
    }

    #[test]
    fn post_chat_message_rejects_an_unseated_creator() {
        let mut game = two_human_game(Some("carol"));
        let result = chat(&mut game, "carol", "hi");
        assert!(result.is_err());
    }

    #[test]
    fn post_chat_message_rejects_an_empty_body() {
        let mut game = two_human_game(Some("alice"));
        let result = chat(&mut game, "alice", "   ");
        assert!(result.is_err());
    }

    #[test]
    fn post_chat_message_rejects_an_over_length_body() {
        let mut game = two_human_game(Some("alice"));
        let body = "x".repeat(MAX_CHAT_MESSAGE_LEN + 1);
        let result = chat(&mut game, "alice", &body);
        assert!(result.is_err());
    }

    #[test]
    fn post_chat_message_appends_for_a_seated_player() {
        let mut game = two_human_game(Some("alice"));
        chat(&mut game, "bob", "  gg  ").expect("bob is seated and should be able to chat");
        assert_eq!(game.messages.len(), 1);
        assert_eq!(game.messages[0].player_id, "bob");
        assert_eq!(
            game.messages[0].display_name, "Seat 1",
            "the name is the seat's"
        );
        // Trimmed, matching `post_chat_message`'s own doc comment.
        assert_eq!(game.messages[0].body, "gg");
    }

    // ========== A departing seat returns its tiles (#21) ==========

    /// Total tiles are conserved when a seat resigns: whatever was on the
    /// rack is back in the bag, so the survivors draw from a full one.
    ///
    /// Before this, three-player games continued against a bag quietly short
    /// of up to a full rack — possibly including a blank or the Q — which
    /// distorted every later draw and brought the endgame forward.
    #[test]
    fn resigning_returns_the_rack_to_the_bag() {
        let mut game = three_human_game();
        start(&mut game);

        let rack_before = game.participants[0].rack.count();
        let bag_before = game.bag.len();
        assert!(rack_before > 0, "a started game should have dealt tiles");

        send(&mut game, GameMessage::Resign { seat: 0 }).expect("seat 0 should be able to resign");

        assert_eq!(
            game.participants[0].rack.count(),
            0,
            "a seat that has left holds no tiles"
        );
        assert_eq!(
            game.bag.len(),
            bag_before + rack_before as usize,
            "every tile from the rack is back in the bag"
        );
    }

    /// The same for a seat retired on time, which sets `resigned` itself
    /// instead of going through `finish_via_resignation`. Two code paths
    /// retire a seat; a fix to only one of them would leave this stranding
    /// tiles exactly as resignation used to.
    #[test]
    fn timing_out_returns_the_rack_to_the_bag() {
        let mut game = three_human_game();
        game.move_time_limit_seconds = 1;
        start(&mut game);
        // Pretend the current seat's turn began long enough ago to expire.
        game.turn_started_at -= 10;

        let seat = game.current_seat as usize;
        let rack_before = game.participants[seat].rack.count();
        let bag_before = game.bag.len();

        let on_turn = game.current_seat;
        game.apply(
            GameCommand::System(SystemMessage::TimeOut { seat: on_turn }),
            NOW,
        )
        .expect("the turn should have expired");

        assert_eq!(game.participants[seat].rack.count(), 0);
        assert_eq!(game.bag.len(), bag_before + rack_before as usize);
    }

    /// `finish_game` deducts every participant's rack value, resigned seats
    /// included, and adds it to whoever goes out. With the rack returned,
    /// that value is zero — so a player who resigned early is not scored
    /// again when the game later ends, and nobody collects a bonus from
    /// tiles belonging to someone who had left.
    ///
    /// This is the second bug the fix closes without touching `finish_game`.
    #[test]
    fn a_resigned_seats_score_is_final_when_the_game_later_finishes() {
        let mut game = three_human_game();
        start(&mut game);
        game.participants[0].score = 42;

        send(&mut game, GameMessage::Resign { seat: 0 }).expect("seat 0 should be able to resign");
        let score_after_resigning = game.participants[0].score;

        // What seat 2 still holds — the only rack that should feed the bonus,
        // since seat 0 has left and seat 1 is the one going out.
        let letter_values = game.rules.letter_values;
        let rack_value = |rack: &Rack| -> i32 {
            rack.counts
                .iter()
                .zip(letter_values.iter())
                .map(|(&count, &value)| count as i32 * value as i32)
                .sum()
        };
        let seat_two_holds = rack_value(&game.participants[2].rack);

        game.finish_game(Some(1), NOW);

        assert_eq!(
            game.participants[0].score, score_after_resigning,
            "finishing later must not move the score of a seat that had left"
        );
        assert_eq!(
            game.final_bonus_points,
            Some(seat_two_holds),
            "the going-out bonus counts only seats still holding tiles"
        );
    }

    /// Claiming a seat must bump `version`, or no client ever sees it.
    ///
    /// The client applies an incoming state only on a strictly greater
    /// version, and that guard is on *every* incoming DTO — so an unbumped
    /// change is invisible over the WebSocket and invisible to an explicit
    /// refetch alike. Observed in preview: a second tab kept showing
    /// "Invited — awaiting response" after the invitation had been accepted,
    /// and only a full page reload corrected it.
    #[test]
    fn claiming_a_seat_bumps_the_version() {
        let mut game = two_human_game(Some("alice"));
        let before = game.version;

        assert!(game.claim_seat(1, "bob".to_string(), "Bob".to_string()));

        assert!(
            game.version > before,
            "version must increase or the change reaches no client: {before} -> {}",
            game.version
        );
        assert_eq!(game.participants[1].player_id.as_deref(), Some("bob"));
        assert_eq!(game.participants[1].display_name, "Bob");
    }

    /// An unknown seat leaves the game untouched — including the version, so
    /// a failed claim does not trigger a pointless reload everywhere.
    #[test]
    fn claiming_an_unknown_seat_changes_nothing() {
        let mut game = two_human_game(Some("alice"));
        let before = game.version;

        assert!(!game.claim_seat(99, "bob".to_string(), "Bob".to_string()));

        assert_eq!(game.version, before);
    }

    /// A deleted creator must not leave the game unmanageable.
    ///
    /// `caller_may_manage_game` matches `caller == Some(creator_id)`, so a
    /// creator id pointing at a deleted account can never be matched again —
    /// the game could never be started, aborted, or have seats changed.
    /// Clearing it puts the game onto the creatorless fallback that function
    /// already provides.
    #[test]
    fn releasing_a_player_clears_the_creator_and_their_seats() {
        let mut game = two_human_game(Some("alice"));
        game.participants[0].player_id = Some("alice".to_string());

        assert!(game.release_player("alice"));

        assert_eq!(game.creator_player_id, None, "creator must be cleared");
        assert_eq!(
            game.participants[0].player_id, None,
            "seat must be unclaimed"
        );
    }

    /// Releasing bumps the version, or no client sees the seat free up —
    /// the same guard that made #45 invisible.
    #[test]
    fn releasing_a_player_bumps_the_version() {
        let mut game = two_human_game(Some("alice"));
        game.participants[0].player_id = Some("alice".to_string());
        let before = game.version;

        assert!(game.release_player("alice"));

        assert!(game.version > before);
    }

    /// A game the account has nothing to do with is left completely alone,
    /// including its version — so deleting one account does not make every
    /// client reload every game.
    #[test]
    fn releasing_an_unrelated_player_changes_nothing() {
        let mut game = two_human_game(Some("alice"));
        let before = game.version;

        assert!(!game.release_player("nobody"));

        assert_eq!(game.version, before);
        assert_eq!(game.creator_player_id.as_deref(), Some("alice"));
    }

    /// Only a game actually under way blocks deletion. A waiting or finished
    /// game does not — it has no turn for the account to be holding up.
    #[test]
    fn only_an_active_seat_counts_as_playing() {
        let mut game = two_human_game(Some("alice"));
        game.participants[0].player_id = Some("alice".to_string());

        assert!(
            !game.has_active_seat_for("alice"),
            "a Waiting game is not under way"
        );

        start(&mut game);
        assert!(game.has_active_seat_for("alice"));

        send(&mut game, GameMessage::Resign { seat: 0 }).expect("seat 0 should resign");
        assert!(
            !game.has_active_seat_for("alice"),
            "a resigned seat is not holding anyone up"
        );
    }

    /// `started_at` is the moment of the single Waiting-to-Active transition
    /// and nothing later touches it: a move is not a start.
    #[test]
    fn started_at_is_set_by_start_and_unchanged_by_later_moves() {
        let mut game = two_human_game(Some("alice"));
        assert_eq!(game.started_at, None, "a waiting game has not started");

        start(&mut game);
        let started = game.started_at.expect("start should stamp started_at");

        game.started_at = Some(started - 1000);
        send(&mut game, GameMessage::Pass { seat: 0 }).expect("seat 0 should be able to pass");
        let _ = send(&mut game, GameMessage::Start); // already Active: a no-op
        assert_eq!(game.started_at, Some(started - 1000));
    }

    /// Every ending path stamps `ended_at` once, and a repeat cannot move it.
    #[test]
    fn ended_at_is_set_by_each_ending_path_and_not_moved_by_a_repeat() {
        let mut aborted = two_human_game(Some("alice"));
        start(&mut aborted);
        send(&mut aborted, GameMessage::Abort).expect("abort");
        assert!(aborted.ended_at.is_some(), "abort should stamp ended_at");

        let mut forced = two_human_game(Some("alice"));
        start(&mut forced);
        forced
            .apply(GameCommand::System(SystemMessage::AdminForceEnd), NOW)
            .expect("force finish");
        assert!(forced.ended_at.is_some(), "force-end should stamp ended_at");

        let mut resigned = two_human_game(Some("alice"));
        start(&mut resigned);
        send(&mut resigned, GameMessage::Resign { seat: 0 }).expect("resign");
        assert_eq!(resigned.status, GameStatus::Finished);
        assert!(
            resigned.ended_at.is_some(),
            "resignation should stamp ended_at"
        );

        resigned.ended_at = Some(100);
        resigned.end_game(GameStatus::Finished, NOW);
        assert_eq!(resigned.ended_at, Some(100));
    }

    #[test]
    fn remove_for_player_rejects_a_game_that_is_not_over() {
        let mut game = two_human_game(Some("alice"));
        let result = game.remove_for_player("alice");
        assert!(result.is_err());
    }

    /// The games panel offers "Remove" for aborted games as well as
    /// finished ones, and this used to reject them — the button was there
    /// and did nothing but produce an error.
    #[test]
    fn remove_for_player_accepts_an_aborted_game() {
        let mut game = two_human_game(Some("alice"));
        start(&mut game);
        send(&mut game, GameMessage::Abort).expect("the creator should be able to abort");
        assert_eq!(game.status, GameStatus::Aborted);

        game.remove_for_player("alice")
            .expect("an aborted game should be removable");
        assert!(
            game.participants
                .iter()
                .find(|p| p.player_id.as_deref() == Some("alice"))
                .expect("alice is seated")
                .removed_by_player
        );
    }

    #[test]
    fn remove_for_player_rejects_someone_not_seated_in_the_game() {
        let mut game = two_human_game(Some("alice"));
        start(&mut game);
        send(&mut game, GameMessage::Resign { seat: 0 }).expect("alice should be able to resign");
        let result = game.remove_for_player("carol");
        assert!(result.is_err());
    }

    #[test]
    fn remove_for_player_only_marks_the_calling_seat() {
        let mut game = two_human_game(Some("alice"));
        start(&mut game);
        send(&mut game, GameMessage::Resign { seat: 0 }).expect("alice should be able to resign");
        game.remove_for_player("alice")
            .expect("alice is seated in this finished game");
        assert!(game.participants[0].removed_by_player);
        assert!(!game.participants[1].removed_by_player);
    }

    #[test]
    fn remove_for_player_falls_back_to_the_game_level_flag_for_an_unseated_creator() {
        // An Engine vs Engine game: the creator holds no seat at all, so
        // there's no `ParticipantState` for `remove_for_player` to mark —
        // it should fall back to `GameSession.removed_by_creator` instead.
        let mut game = GameSession::new(
            "game-2".to_string(),
            vec![
                participant(0, SeatKind::Engine, None),
                participant(1, SeatKind::Engine, None),
            ],
            Some("carol".to_string()),
            42,
            VariantRules::official(),
            3600,
        );
        game.status = GameStatus::Finished;
        game.remove_for_player("carol")
            .expect("carol created this game and should be able to remove it");
        assert!(game.removed_by_creator);
        assert!(game.participants.iter().all(|p| !p.removed_by_player));
    }

    #[test]
    fn swap_seats_reorders_participants_and_updates_seat_numbers() {
        let mut game = two_human_game(Some("alice"));
        assert_eq!(game.participants[0].player_id.as_deref(), Some("alice"));
        assert_eq!(game.participants[1].player_id.as_deref(), Some("bob"));

        game.swap_seats(0, 1)
            .expect("both seats are filled and the game hasn't started");

        assert_eq!(game.participants[0].player_id.as_deref(), Some("bob"));
        assert_eq!(game.participants[0].seat_number, 0);
        assert_eq!(game.participants[1].player_id.as_deref(), Some("alice"));
        assert_eq!(game.participants[1].seat_number, 1);
    }

    #[test]
    fn swap_seats_rejects_an_unknown_seat() {
        let mut game = two_human_game(Some("alice"));
        let result = game.swap_seats(0, 5);
        assert!(result.is_err());
    }

    #[test]
    fn swap_seats_rejects_once_the_game_has_started() {
        let mut game = two_human_game(Some("alice"));
        start(&mut game);
        let result = game.swap_seats(0, 1);
        assert!(result.is_err());
    }

    #[test]
    fn version_strictly_increases_on_each_state_change_and_surfaces_in_the_dto() {
        let mut game = two_human_game(Some("alice"));
        let v_new = game.version;
        start(&mut game);
        let v_start = game.version;
        assert!(v_start > v_new, "start should bump the version");
        send(&mut game, GameMessage::Pass { seat: 0 }).expect("seat 0 is on turn after start");
        let v_move = game.version;
        assert!(v_move > v_start, "a move should bump the version");
        // The DTO the client sees carries the current version.
        assert_eq!(game.to_dto().version, game.version);
        // A rejected action does not decrease it (monotonicity holds).
        let _ = send(&mut game, GameMessage::Pass { seat: 0 }); // out of turn now → error, no state change
        assert!(game.version >= v_move);
    }

    #[test]
    fn swap_seats_rejects_while_a_human_seat_is_still_unclaimed() {
        let mut game = GameSession::new(
            "game-3".to_string(),
            vec![
                participant(0, SeatKind::Human, Some("alice")),
                participant(1, SeatKind::Human, None),
            ],
            Some("alice".to_string()),
            42,
            VariantRules::official(),
            3600,
        );
        let result = game.swap_seats(0, 1);
        assert!(result.is_err());
    }
}
