//! **The one handler** (71-03, *One version, moved in one place*): the only
//! code that changes how a game is played.
//!
//! A child of `game_state`, so it reaches the session's private fields and
//! private rules (`place_move`, `finish_game`, …) that no other module can.
//! A second writer outside this module does not compile.

use game_wire::{GameMessage, PlayerId, SeatId};
use rules_shared::{MoveError, format_move_error};

use super::{GameSession, MAX_CHAT_MESSAGE_LEN, Refusal};
use api::game::{GameEventDto, InfoReason};
use api::settings::{MAX_MOVE_TIME_LIMIT_SECONDS, MIN_MOVE_TIME_LIMIT_SECONDS, MINIMUM_SEATS};
use api::{GameStatus, Reason};

/// The end a change caused: the winner and the end-of-game rack adjustments.
pub use api::game::GameEndDto as GameEnd;

/// Every way a game can be played, in one enum: a message a player may send
/// or one only the server issues.
#[derive(Debug, Clone, PartialEq)]
pub enum GameCommand {
    /// A client's message, and who sent it.
    ///
    /// `apply` is a function of the game and the message, and the sender is
    /// checked before it (71-03: "The caller's role is checked before
    /// `apply`, for all but three messages"). It is here because a chat message records its author, which
    /// `GameMessage::ChatPosted` does not name, and because a hide, a seat's
    /// withdrawal and an invitation's answer are the sender's own. **Every
    /// message has an account to name**: the link a message comes through knows
    /// its caller, a bot's account included.
    Player {
        sender: PlayerId,
        message: GameMessage,
        /// What a message that adds a seat needs and a game cannot look up
        /// for itself, which its sender's Game service has.
        resolved: Option<Resolved>,
    },
    /// The server's own message, which no client can build.
    System(SystemMessage),
}

impl GameCommand {
    /// A player's message, sent by `sender`.
    pub fn sent_by(sender: PlayerId, message: GameMessage) -> Self {
        Self::Player {
            sender,
            message,
            resolved: None,
        }
    }

    /// The same message with the lookup a seat being added needs.
    pub fn resolving(mut self, lookup: Resolved) -> Self {
        if let Self::Player { resolved, .. } = &mut self {
            *resolved = Some(lookup);
        }
        self
    }
}

/// What the Game service looked up before `apply` for a message that adds a
/// seat, because a game holds no accounts: `apply` is a function of the game
/// and the message, and a name or a bot's engine is neither.
///
/// `engine_id` is transitional: the bot's account is `player`, and the old DTOs
/// still read the engine from the seat. `display_name` goes with the other
/// copies of a name on the seat when #268 switches reads to the new DTOs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolved {
    /// The account the message's name resolves to (a seat by name), or a
    /// bot's (a bot's seat).
    pub player: Option<PlayerId>,
    /// What the seat is called: the name as its owner spells it for a seat by
    /// name, otherwise the label the creator gave it.
    pub display_name: String,
    /// The engine a bot's seat runs.
    pub engine_id: Option<String>,
}

/// What only the server issues, in `server-game` so no client can build one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemMessage {
    /// The emailed link's holder, signed in as `by`, accepts (INV-2): the
    /// seat goes to `by`. `display_name` is their name now, which a game holds
    /// no accounts to look up.
    LinkAccepted {
        seat: SeatId,
        by: PlayerId,
        display_name: String,
    },
    /// The emailed link's holder declines, which names nobody (INV-2).
    LinkDeclined { seat: SeatId },
    /// An administrator deleted the account: its seats are unclaimed and a
    /// game it created is left with no creator. A change the server issues,
    /// because no player does.
    AccountDeleted { player: PlayerId },
    /// The seat on turn ran out its time (`move_time_limit_seconds`).
    TimeOut { seat: u8 },
    /// An administrator aborts the game, in any state but over (GAME-11): the
    /// log's `Aborted` row names the administrator as its actor.
    AdminAbort,
    /// A move-time reminder went out for the seat, so it is not sent twice.
    ReminderSent { seat: u8 },
    /// The account was renamed (71-03, *Which changes move which counter*): the
    /// game keeps no name, so nothing in it changes, but every client watching
    /// it is told, and the version moves by one. The Game service sends it only
    /// to a game that still names the account
    /// ([`GameSession::mentioned_players`]), which `apply` has no way to check.
    UpdateUserDetails { player: PlayerId },
}

/// What a change was, structured, for the log and for the client
/// (71-03, *The message*). The server converts it to
/// `api::game::GameEventDto` for the game log (`GameEvent::to_dto`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameEvent {
    Placed {
        seat: u8,
        main_word: String,
        score: i32,
        ended: Option<GameEnd>,
    },
    Passed {
        seat: u8,
        ended: Option<GameEnd>,
    },
    Exchanged {
        seat: u8,
        count: u8,
        ended: Option<GameEnd>,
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
    Started,
    Aborted,
    EditionChanged {
        variant: String,
    },
    MoveTimeLimitChanged {
        move_time_limit_seconds: u64,
    },
    SeatAdded {
        seat: SeatId,
    },
    SeatWithdrawn {
        seat: SeatId,
    },
    SeatsSwapped {
        a: SeatId,
        b: SeatId,
    },
    /// A player hid the game from their list: a seat's, or the creator's own
    /// where they hold none.
    SeatHidden {
        seat: Option<SeatId>,
    },
    ChatPosted {
        player: PlayerId,
    },
    ReminderSent {
        seat: u8,
    },
    InvitationAccepted {
        seat: SeatId,
    },
    InvitationDeclined {
        seat: SeatId,
    },
    /// The creator asked to keep a waiting game (RET-3).
    KeepRequested,
    /// A deleted account was taken off the game's seats or its creator.
    PlayerReleased,
    /// A player in the game was renamed. The name is not in the event: a view
    /// resolves it from the players it is built with.
    UserDetailsUpdated {
        player: PlayerId,
    },
}

impl GameEvent {
    /// Whether the change is RET-3's activity, which the save records in
    /// `games.last_activity_at`: a seat added, withdrawn, reordered, accepted
    /// or declined, a change of the terms, or a keep on a waiting game
    /// (`KeepRequested` is only made of one). Never a chat, a hide, a rename or a reminder; and a move or the
    /// start belong to the games' own reading of activity, which is the latest
    /// move.
    pub fn is_activity(&self) -> bool {
        matches!(
            self,
            Self::SeatAdded { .. }
                | Self::SeatWithdrawn { .. }
                | Self::SeatsSwapped { .. }
                | Self::InvitationAccepted { .. }
                | Self::InvitationDeclined { .. }
                | Self::KeepRequested
                | Self::EditionChanged { .. }
                | Self::MoveTimeLimitChanged { .. }
        )
    }

    /// The event's tag: the `kind` of its `GameEventDto`, which is the log's
    /// `kind` column. The server's own `PlayerReleased` has no DTO and is
    /// named here alone.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Placed { .. } => "placed",
            Self::Passed { .. } => "passed",
            Self::Exchanged { .. } => "exchanged",
            Self::Resigned { .. } => "resigned",
            Self::ForceResigned { .. } => "force_resigned",
            Self::TimedOut { .. } => "timed_out",
            Self::Started => "started",
            Self::Aborted => "aborted",
            Self::EditionChanged { .. } => "edition_changed",
            Self::MoveTimeLimitChanged { .. } => "move_time_limit_changed",
            Self::SeatAdded { .. } => "seat_added",
            Self::SeatWithdrawn { .. } => "seat_withdrawn",
            Self::SeatsSwapped { .. } => "seats_swapped",
            Self::SeatHidden { .. } => "seat_hidden",
            Self::ChatPosted { .. } => "chat_posted",
            Self::ReminderSent { .. } => "reminder_sent",
            Self::InvitationAccepted { .. } => "invitation_accepted",
            Self::InvitationDeclined { .. } => "invitation_declined",
            Self::KeepRequested => "keep_requested",
            Self::PlayerReleased => "player_released",
            Self::UserDetailsUpdated { .. } => "user_details_updated",
        }
    }

    /// The event as the wire carries it, safe for any recipient (71-05b,
    /// *Structured descriptions*). `game` is the game after the change: a chat
    /// message names its author's seat, which the event does not. `None` for
    /// `PlayerReleased`, which the wire has no event for.
    pub fn to_dto(&self, game: &GameSession) -> Option<GameEventDto> {
        use GameEventDto as Dto;
        Some(match self {
            Self::Placed {
                seat,
                main_word,
                score,
                ended,
            } => Dto::Placed {
                seat: *seat,
                main_word: main_word.clone(),
                score: *score,
                ended: ended.clone(),
            },
            Self::Passed { seat, ended } => Dto::Passed {
                seat: *seat,
                ended: ended.clone(),
            },
            Self::Exchanged { seat, count, ended } => Dto::Exchanged {
                seat: *seat,
                count: *count,
                ended: ended.clone(),
            },
            Self::Resigned { seat } => Dto::Resigned { seat: *seat },
            Self::ForceResigned { seat } => Dto::ForceResigned { seat: *seat },
            Self::TimedOut { seat } => Dto::TimedOut { seat: *seat },
            Self::Started => Dto::Started,
            Self::Aborted => Dto::Aborted,
            Self::EditionChanged { variant } => Dto::EditionChanged {
                variant: variant.clone(),
            },
            Self::MoveTimeLimitChanged {
                move_time_limit_seconds,
            } => Dto::MoveTimeLimitChanged {
                move_time_limit_seconds: *move_time_limit_seconds,
            },
            Self::SeatAdded { seat } => Dto::SeatAdded { seat: seat.0 },
            Self::SeatWithdrawn { seat } => Dto::SeatWithdrawn { seat: seat.0 },
            Self::SeatsSwapped { a, b } => Dto::SeatsSwapped { a: a.0, b: b.0 },
            Self::SeatHidden { seat } => Dto::SeatHidden {
                seat: seat.map(|seat| seat.0),
            },
            Self::ChatPosted { player } => Dto::ChatPosted {
                // The author's seat by its id, which the start never changes;
                // none for a creator who holds no seat.
                seat: game
                    .seats()
                    .iter()
                    .find(|seat| seat.player.as_ref() == Some(player))
                    .map(|seat| seat.id.0),
                player: player.0.clone(),
            },
            Self::ReminderSent { seat } => Dto::ReminderSent { seat: *seat },
            Self::InvitationAccepted { seat } => Dto::InvitationAccepted { seat: seat.0 },
            Self::InvitationDeclined { seat } => Dto::InvitationDeclined { seat: seat.0 },
            Self::KeepRequested => Dto::KeepRequested,
            Self::UserDetailsUpdated { player } => Dto::UserDetailsUpdated {
                player: player.0.clone(),
            },
            Self::PlayerReleased => return None,
        })
    }
}

/// The result of an accepted change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// The game's version after the change. Unchanged by a message that
    /// shows no client anything (`ReminderSent`) and by one that changes
    /// nothing ([`Applied::unchanged`]).
    pub version: i64,
    /// What the change was; `None` where nothing changed, and nothing is
    /// recorded or published.
    pub event: Option<GameEvent>,
    /// Set when the change ended the game: the caller settles stats, and
    /// ratings for `Played`, on the edge.
    pub finished: Option<Finish>,
    /// What a success tells the client where it is not the change it asked
    /// for: `GameAlreadyStarted` for a second start.
    pub info: Option<InfoReason>,
}

impl Applied {
    /// A success that changed nothing (71-03, *One version, moved in one
    /// place*): no event, no version bump, nothing to publish, and `info`
    /// says why.
    fn unchanged(version: i64, info: InfoReason) -> Self {
        Self {
            version,
            event: None,
            finished: None,
            info: Some(info),
        }
    }

    /// A success that changed nothing and needs no explaining: a seat swapped
    /// with itself.
    fn nothing(version: i64) -> Self {
        Self {
            version,
            event: None,
            finished: None,
            info: None,
        }
    }
}

/// How a game ended, where a change ended it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// By its rules: going out, the scoreless-turn limit, or the last seat
    /// left standing after resignations or time-outs. What it does to ratings
    /// is `stats::settle_ratings`'s, which reads the move types.
    Played,
}

/// Which change of a game not started came after the start. Each keeps the sentence
/// its route has always answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeforeStart {
    Add,
    Withdraw,
    Reorder,
    /// Accepting or declining an invitation.
    Invitation,
    /// The edition or the time per move.
    Terms,
    /// Calling the game off.
    CallOff,
}

/// Why a message was refused. A refused message changes nothing and moves no
/// counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    NotYourTurn {
        seat: u8,
    },
    /// The seat has already left the game.
    SeatNotPlaying {
        seat: u8,
    },
    UnknownSeat {
        seat: u8,
    },
    /// A play, pass or exchange in a game that is not under way.
    GameNotActive,
    /// A resignation in a game that is not under way.
    GameNotActiveToResign,
    /// A force-resignation in a game that is not under way.
    GameNotActiveToForceResign,
    /// An abort of a game that has not started, which is called off instead.
    GameNotActiveToAbort,
    /// An abort or a calling off of a game already `Finished` or `Aborted`.
    GameOver,
    /// No edition that a new game may be played in has this name.
    UnknownEdition {
        variant: String,
    },
    MoveTimeLimitOutOfRange {
        requested: u64,
    },
    /// A start, a keep, an accept or a decline on an aborted game: the
    /// player is told why. Checked before anything else about an invitation
    /// (71-04, *Who may accept*); only an `Active` or `Finished` game answers a
    /// start or a keep with `InfoReason::GameAlreadyStarted`.
    GameAborted,
    /// An accept or decline by somebody the invitation was not sent to: the
    /// seat's addressee is another, or an emailed seat names no addressee.
    NotYourInvitation,
    /// The invitation's seat is no longer there to be had: it is held or in
    /// play, or a link's seat is not an emailed one still `Invited`, or is
    /// addressed to another account (INV-3).
    InvitationNotAvailable,
    /// A change that only a game not started takes, after the start.
    AfterStart(BeforeStart),
    /// A start while a seat is still `Invited`: it might yet be filled.
    SeatsNotFilled,
    /// A start with fewer than `MINIMUM_SEATS` seats left once the spent ones
    /// drop (GAME-3).
    TooFewSeats,
    /// A seat that is declined or withdrawn is spent for good (GAME-9).
    SeatSpent,
    /// No seat of the game has this id.
    UnknownSeatId(SeatId),
    /// A hide before the game is over, or the seat is done with it.
    GameNotOver,
    CreatorSeatProtected,
    NotSeated,
    ChatEmpty,
    ChatTooLong {
        length: usize,
    },
    IllegalMove(MoveError),
    /// The rack no longer holds the tiles a validated move plays.
    RackMismatch,
    /// An exchange for more tiles than the bag holds.
    BagTooSmall,
    /// An exchange naming a tile the seat does not hold.
    TilesNotInRack,
    /// A time-out of a turn that is not overdue.
    NotOverdue,
    /// A reminder already recorded for this turn.
    ReminderAlreadySent {
        seat: u8,
    },
    /// A rule reached a state it should not.
    Unknown(String),
}

impl From<ApplyError> for Refusal {
    /// Each refusal keeps the `Reason` and the sentence it has always had, so
    /// the routes answer as they did.
    fn from(error: ApplyError) -> Self {
        match error {
            ApplyError::NotYourTurn { seat } => {
                refusal!(Reason::NotYourTurn, "It is not seat {seat}'s turn")
            }
            ApplyError::SeatNotPlaying { .. } => Refusal::new(
                Reason::SeatAlreadyResigned,
                "That seat has already resigned",
            ),
            ApplyError::UnknownSeat { seat } => {
                refusal!(Reason::UnknownSeat, "Unknown seat {seat}")
            }
            ApplyError::GameNotActive => Refusal::new(Reason::GameNotActive, "Game is not active"),
            ApplyError::GameNotActiveToResign => {
                Refusal::new(Reason::GameNotActive, "The game must be active to resign")
            }
            ApplyError::GameNotActiveToForceResign => Refusal::new(
                Reason::GameNotActive,
                "The game must be active to force-resign a seat",
            ),
            ApplyError::GameNotActiveToAbort => {
                Refusal::new(Reason::GameNotActive, "The game must be active to abort")
            }
            ApplyError::UnknownEdition { variant } => {
                refusal!(Reason::UnknownVariant, "Unknown game variant '{variant}'")
            }
            ApplyError::MoveTimeLimitOutOfRange { requested } => {
                let (least, most) = (MIN_MOVE_TIME_LIMIT_SECONDS, MAX_MOVE_TIME_LIMIT_SECONDS);
                refusal!(
                    Reason::MoveTimeLimitOutOfRange,
                    "move_time_limit_seconds must be between {least} and {most} seconds (got {requested})"
                )
                .with_violation(
                    "move_time_limit_seconds",
                    requested,
                    requested.clamp(least, most),
                )
            }
            ApplyError::GameOver => {
                Refusal::new(Reason::GameAlreadyEnded, "The game has already ended")
            }
            ApplyError::AfterStart(BeforeStart::Add) => Refusal::new(
                Reason::GameNotWaiting,
                "Seats can only be added before the game starts",
            ),
            ApplyError::AfterStart(BeforeStart::Withdraw) => Refusal::new(
                Reason::GameNotWaiting,
                "A seat can only be withdrawn before the game starts",
            ),
            ApplyError::AfterStart(BeforeStart::Reorder) => Refusal::new(
                Reason::GameNotWaiting,
                "Seats can only be reordered before the game starts",
            ),
            ApplyError::AfterStart(BeforeStart::Invitation) => Refusal::new(
                Reason::GameNotWaiting,
                "An invitation can only be answered before the game starts",
            ),
            ApplyError::AfterStart(BeforeStart::Terms) => Refusal::new(
                Reason::GameNotWaiting,
                "The edition and the time per move can only be changed before the game starts",
            ),
            ApplyError::AfterStart(BeforeStart::CallOff) => Refusal::new(
                Reason::GameNotWaiting,
                "A game can only be called off before it starts",
            ),
            ApplyError::GameAborted => {
                Refusal::new(Reason::GameAborted, "This game was called off")
            }
            ApplyError::NotYourInvitation => Refusal::new(
                Reason::NotYourInvitation,
                "This invitation was not sent to you",
            ),
            ApplyError::InvitationNotAvailable => Refusal::new(
                Reason::InvitationNotAvailable,
                "This invitation is no longer available",
            ),
            ApplyError::SeatsNotFilled => Refusal::new(
                Reason::SeatsNotFilled,
                "Every seat must be filled before the game can start",
            ),
            ApplyError::TooFewSeats => Refusal::new(
                Reason::TooFewSeats,
                format!("A game needs at least {MINIMUM_SEATS} seats"),
            ),
            ApplyError::SeatSpent => Refusal::new(
                Reason::InvitationNotAvailable,
                "That seat has already been declined or withdrawn",
            ),
            ApplyError::UnknownSeatId(_) => Refusal::new(Reason::UnknownSeat, "Unknown seat"),
            ApplyError::GameNotOver => Refusal::new(
                Reason::GameNotOver,
                "Only games that are over can be removed",
            ),
            ApplyError::CreatorSeatProtected => Refusal::new(
                Reason::CreatorSeatProtected,
                "The creator's own seat can't be force-resigned",
            ),
            ApplyError::NotSeated => Refusal::new(
                Reason::NotSeated,
                "Only the game's members can chat in this game",
            ),
            ApplyError::ChatEmpty => {
                Refusal::new(Reason::ChatEmpty, "Chat message cannot be empty")
            }
            ApplyError::ChatTooLong { length } => refusal!(
                Reason::ChatTooLong,
                "Chat message cannot exceed {MAX_CHAT_MESSAGE_LEN} characters"
            )
            .with_violation("body", length as u64, MAX_CHAT_MESSAGE_LEN as u64),
            ApplyError::IllegalMove(error) => {
                Refusal::new(Reason::MoveRefused, format_move_error(&error))
            }
            ApplyError::RackMismatch => {
                Refusal::new(Reason::MoveRefused, "Rack no longer matches move")
            }
            ApplyError::BagTooSmall => Refusal::new(
                Reason::MoveRefused,
                "Not enough tiles left in bag to exchange",
            ),
            ApplyError::TilesNotInRack => {
                Refusal::new(Reason::MoveRefused, "Rack does not contain exchange tiles")
            }
            ApplyError::NotOverdue => Refusal::defect(
                Reason::Internal,
                "a time-out was sent for a turn that is not overdue",
            ),
            ApplyError::ReminderAlreadySent { seat } => Refusal::defect(
                Reason::Internal,
                format!("a reminder was sent twice for seat {seat}"),
            ),
            ApplyError::Unknown(cause) => Refusal::defect(Reason::Internal, cause),
        }
    }
}

impl GameSession {
    /// **The only method that plays a game.** Validates, applies, advances
    /// the version, records the event, in that order: a refused message
    /// changes nothing and moves no counter. `now` is the clock, Unix
    /// seconds, read once by the caller.
    ///
    /// Who sent the message is checked before this, by the handler, except
    /// that an invitation's own addressee is checked here, so the one winner of
    /// a race for it is decided in one place, under the game's lock. It
    /// changes the game in memory only: the Game service
    /// (`app/game_service.rs`) calls it, under the lock, then saves, logs and
    /// publishes, and refuses a deleted game first.
    pub fn apply(&mut self, command: GameCommand, now: i64) -> Result<Applied, ApplyError> {
        self.apply_measured(command, now, None)
    }

    /// `apply` for a move whose duration the caller measured, a bot's, from the
    /// view it answered to its submit with the permit wait included, in
    /// microseconds. A human's move records its turn's wall clock instead.
    pub(crate) fn apply_measured(
        &mut self,
        command: GameCommand,
        now: i64,
        elapsed_us: Option<u64>,
    ) -> Result<Applied, ApplyError> {
        let was_finished = self.status == GameStatus::Finished;

        // Whether a client could see the change: everything but a reminder.
        let mut visible = true;
        let event = match command {
            GameCommand::Player {
                sender,
                message,
                resolved,
            } => match message {
                GameMessage::Place { seat, candidate } => {
                    self.place_move(seat, candidate, now, elapsed_us)?
                }
                GameMessage::Pass { seat } => self.pass_turn(seat, now, elapsed_us)?,
                GameMessage::Exchange { seat, tiles } => {
                    self.exchange_tiles(seat, tiles, now, elapsed_us)?
                }
                GameMessage::Resign { seat } => self.resign_seat(seat, now, elapsed_us)?,
                GameMessage::ForceResign { seat } => self.force_resign_seat(seat, now)?,
                GameMessage::Abort => {
                    if self.status == GameStatus::Waiting {
                        return Err(ApplyError::GameNotActiveToAbort);
                    }
                    self.abort_game(now, "Game aborted by the creator")?
                }
                GameMessage::CallOff => self.call_off(&sender, now)?,
                GameMessage::EditionChanged { variant } => {
                    match self.change_edition(variant, now)? {
                        Some(event) => event,
                        None => return Ok(Applied::nothing(self.version)),
                    }
                }
                GameMessage::MoveTimeLimitChanged {
                    move_time_limit_seconds,
                } => match self.change_move_time_limit(move_time_limit_seconds, now)? {
                    Some(event) => event,
                    None => return Ok(Applied::nothing(self.version)),
                },
                GameMessage::Start => {
                    match self.status {
                        GameStatus::Waiting => {}
                        // A start after the start is a success that changes
                        // nothing, as a keep after it is.
                        GameStatus::Active | GameStatus::Finished => {
                            return Ok(Applied::unchanged(
                                self.version,
                                InfoReason::GameAlreadyStarted,
                            ));
                        }
                        GameStatus::Aborted => return Err(ApplyError::GameAborted),
                    }
                    self.check_can_start()?;
                    self.begin(now);
                    GameEvent::Started
                }
                GameMessage::ChatPosted { body } => {
                    self.post_chat(&sender, body, resolved, now)?;
                    GameEvent::ChatPosted { player: sender }
                }
                GameMessage::SeatAdded { seat } => self.add_seat(seat, resolved)?,
                GameMessage::InvitationAccepted { seat } => {
                    self.accept_invitation(seat, &sender, resolved)?
                }
                GameMessage::InvitationDeclined { seat } => {
                    self.decline_invitation(seat, &sender)?
                }
                GameMessage::SeatWithdrawn { seat } => self.withdraw_seat(seat)?,
                GameMessage::KeepRequested => match self.status {
                    GameStatus::Waiting => GameEvent::KeepRequested,
                    // A game that never started cannot be kept as started.
                    GameStatus::Aborted => return Err(ApplyError::GameAborted),
                    // A keep after the start is a success that changes
                    // nothing (71-03, *One version, moved in one place*).
                    GameStatus::Active | GameStatus::Finished => {
                        return Ok(Applied::unchanged(
                            self.version,
                            InfoReason::GameAlreadyStarted,
                        ));
                    }
                },
                GameMessage::SeatsSwapped { a, b } => match self.swap_seats(a, b)? {
                    Some(event) => event,
                    None => return Ok(Applied::nothing(self.version)),
                },
                GameMessage::Hide { seat } => {
                    let event = self.hide(seat, &sender)?;
                    // One player's own list, not what any client is shown.
                    visible = false;
                    event
                }
            },
            GameCommand::System(message) => match message {
                SystemMessage::LinkAccepted {
                    seat,
                    by,
                    display_name,
                } => match self.accept_by_link(seat, &by, display_name)? {
                    Some(event) => event,
                    // The seat is already theirs: the link followed again.
                    None => return Ok(Applied::nothing(self.version)),
                },
                SystemMessage::LinkDeclined { seat } => self.decline_by_link(seat)?,
                SystemMessage::AccountDeleted { player } => {
                    if !self.release_player(&player.0) {
                        return Ok(Applied::nothing(self.version));
                    }
                    GameEvent::PlayerReleased
                }
                // Nothing in the game changes: it names the account by its ID.
                // The version moves, and the event tells each client to read
                // the name again.
                SystemMessage::UpdateUserDetails { player } => {
                    GameEvent::UserDetailsUpdated { player }
                }
                SystemMessage::TimeOut { seat } => {
                    if self.status != GameStatus::Active {
                        return Err(ApplyError::GameNotActive);
                    }
                    if seat != self.current_seat {
                        return Err(ApplyError::NotYourTurn { seat });
                    }
                    // TIME-3, decided once in `is_turn_overdue_at`.
                    if !self.is_turn_overdue_at(now) {
                        return Err(ApplyError::NotOverdue);
                    }
                    self.time_out(seat, now)?;
                    GameEvent::TimedOut { seat }
                }
                SystemMessage::AdminAbort => self.admin_abort(now)?,
                SystemMessage::ReminderSent { seat } => {
                    if self.status != GameStatus::Active {
                        return Err(ApplyError::GameNotActive);
                    }
                    let turn = self.turn;
                    let held = self
                        .seats
                        .get_mut(seat as usize)
                        .ok_or(ApplyError::UnknownSeat { seat })?;
                    if held.reminder_sent_turn == Some(turn) {
                        return Err(ApplyError::ReminderAlreadySent { seat });
                    }
                    held.reminder_sent_turn = Some(turn);
                    visible = false;
                    GameEvent::ReminderSent { seat }
                }
            },
        };

        if visible {
            self.version += 1;
        }
        let finished =
            (self.status == GameStatus::Finished && !was_finished).then_some(Finish::Played);
        Ok(Applied {
            version: self.version,
            event: Some(event),
            finished,
            info: None,
        })
    }
}

#[cfg(test)]
mod tests {
    //! The one handler's rules (71-03): every accepted command moves the
    //! version by one and no refused one moves it; `turn` moves only for a
    //! word, a pass or an exchange; a refusal changes nothing at all.

    use super::*;
    use crate::game_state::{Seat, SeatState};
    use api::SeatKind;
    use game_wire::SeatId;
    use rules_shared::MoveGenerator as _;
    use rules_shared::{Letter, Rack, RulesEngine, Tile, VariantRules};

    const NOW: i64 = 1_800_000_000;

    fn seat(number: u8, player: &str) -> Seat {
        Seat::claimed(
            Some(PlayerId(player.to_string())),
            format!("Seat {number}"),
            SeatKind::Human,
            None,
        )
    }

    /// Alice (the creator), Bob and, if asked, Carol, waiting to start.
    fn waiting(seats: usize) -> GameSession {
        let players = [("alice", 0u8), ("bob", 1), ("carol", 2)];
        GameSession::new(
            "game".to_string(),
            players[..seats]
                .iter()
                .map(|(player, number)| seat(*number, player))
                .collect(),
            Some("alice".to_string()),
            7,
            VariantRules::official(),
            3600,
        )
    }

    fn started(seats: usize) -> GameSession {
        let mut game = waiting(seats);
        send(&mut game, GameMessage::Start).expect("a waiting game starts");
        game
    }

    fn send(game: &mut GameSession, message: GameMessage) -> Result<Applied, ApplyError> {
        game.apply(
            GameCommand::sent_by(crate::game_state::anyone(), message),
            NOW,
        )
    }

    fn rack_of(letters: &[char]) -> Rack {
        let mut rack = Rack::default();
        for letter in letters {
            rack.add_letter(Letter::from(*letter));
        }
        rack
    }

    /// The opening word the rules engine finds for `rack`.
    fn opening(game: &GameSession, rack: &Rack) -> rules_shared::MoveCandidate {
        let engine = RulesEngine {
            rules: &game.rules,
            dictionary: rules_shared::dictionary_by_name(&game.rules.language).unwrap(),
        };
        engine
            .enumerate_legal_moves(game.state(), rack)
            .next()
            .expect("the rack has an opening move")
    }

    /// Everything a refused message must leave alone.
    fn picture(game: &GameSession) -> (i64, i64, GameStatus, u8, Vec<Rack>, usize, usize, usize) {
        (
            game.version(),
            game.turn(),
            game.status,
            game.current_seat,
            game.seats().iter().map(Seat::rack).collect(),
            game.bag().len(),
            game.moves.len(),
            game.messages.len(),
        )
    }

    fn refused(game: &mut GameSession, message: GameMessage, why: ApplyError) {
        let before = picture(game);
        assert_eq!(send(game, message).unwrap_err(), why);
        assert_eq!(picture(game), before, "a refusal changes nothing");
    }

    // ---- start, and the counters ------------------------------------------

    #[test]
    fn start_deals_the_racks_and_moves_the_version_and_leaves_the_turn_at_zero() {
        let mut game = waiting(2);
        let version = game.version();
        let applied = send(&mut game, GameMessage::Start).unwrap();
        assert_eq!(applied.event, Some(GameEvent::Started));
        assert_eq!(applied.version, version + 1);
        assert_eq!(game.version(), version + 1);
        assert_eq!(game.turn(), 0, "the start takes no turn");
        assert_eq!(game.status, GameStatus::Active);
        assert_eq!(applied.finished, None);
        assert!(game.seats().iter().all(|p| p.rack().count() > 0));
        assert_eq!(game.started_at, Some(NOW));
    }

    #[test]
    fn a_second_start_succeeds_with_nothing_applied() {
        let mut game = started(2);
        let (version, turn) = (game.version(), game.turn());
        let applied = send(&mut game, GameMessage::Start).unwrap();
        assert_eq!(applied.event, None);
        assert_eq!(applied.info, Some(InfoReason::GameAlreadyStarted));
        assert_eq!(applied.version, version);
        assert_eq!(applied.finished, None);
        assert_eq!(game.version(), version);
        assert_eq!(game.turn(), turn);
    }

    #[test]
    fn a_start_for_an_aborted_game_is_refused() {
        let mut game = waiting(2);
        send(&mut game, GameMessage::CallOff).unwrap();
        refused(&mut game, GameMessage::Start, ApplyError::GameAborted);
    }

    #[test]
    fn a_keep_for_an_aborted_game_is_refused() {
        let mut game = waiting(2);
        send(&mut game, GameMessage::CallOff).unwrap();
        refused(
            &mut game,
            GameMessage::KeepRequested,
            ApplyError::GameAborted,
        );
    }

    #[test]
    fn version_rises_by_one_for_each_accepted_command_and_never_for_a_refused_one() {
        let mut game = started(3);
        let mut last = game.version();
        let plan: Vec<(GameCommand, bool)> = vec![
            (
                GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Pass { seat: 0 }),
                true,
            ),
            (
                GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Pass { seat: 0 }),
                false,
            ),
            (
                GameCommand::sent_by(
                    PlayerId("carol".into()),
                    GameMessage::ChatPosted { body: "hi".into() },
                ),
                true,
            ),
            (
                GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Resign { seat: 2 }),
                true,
            ),
            (
                GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Resign { seat: 2 }),
                false,
            ),
            (
                GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Pass { seat: 1 }),
                true,
            ),
        ];
        for (command, accepted) in plan {
            let result = game.apply(command, NOW);
            assert_eq!(result.is_ok(), accepted);
            let expected = if accepted { last + 1 } else { last };
            assert_eq!(game.version(), expected);
            if let Ok(applied) = result {
                assert_eq!(applied.version, game.version());
            }
            last = game.version();
        }
    }

    // ---- the plays ---------------------------------------------------------

    #[test]
    fn a_word_scores_refills_the_rack_and_moves_both_counters() {
        let mut game = started(2);
        let rack = rack_of(&['A', 'T']);
        game.seats[0].set_rack(rack);
        game.bag = vec![Tile::Letter(Letter::from('X')); 20];
        let candidate = opening(&game, &rack);
        let (version, turn) = (game.version(), game.turn());

        let applied = send(&mut game, GameMessage::Place { seat: 0, candidate }).unwrap();

        let GameEvent::Placed {
            seat, score, ended, ..
        } = applied.event.unwrap()
        else {
            panic!("a word is a Placed event");
        };
        assert_eq!((seat, ended), (0, None));
        assert_eq!(game.seats()[0].score(), score);
        assert!(score > 0);
        assert_eq!(game.seats()[0].rack().count(), 7, "refilled from the bag");
        assert_eq!(game.version(), version + 1);
        assert_eq!(game.turn(), turn + 1);
        assert_eq!(game.current_seat, 1);
        assert_eq!(game.moves.len(), 1);
    }

    #[test]
    fn a_word_out_of_turn_is_refused_and_changes_nothing() {
        let mut game = started(2);
        let rack = rack_of(&['A', 'T']);
        game.seats[1].set_rack(rack);
        let candidate = opening(&game, &rack);
        refused(
            &mut game,
            GameMessage::Place { seat: 1, candidate },
            ApplyError::NotYourTurn { seat: 1 },
        );
    }

    #[test]
    fn an_illegal_word_is_refused_and_leaves_the_rack_and_the_board() {
        let mut game = started(2);
        let rack = rack_of(&['A', 'T']);
        game.seats[0].set_rack(rack);
        let mut candidate = opening(&game, &rack);
        // Off the start square, so it connects to nothing.
        candidate.start.x = 0;
        candidate.start.y = 0;
        let before = picture(&game);
        let error = send(&mut game, GameMessage::Place { seat: 0, candidate }).unwrap_err();
        assert!(matches!(error, ApplyError::IllegalMove(_)), "{error:?}");
        assert_eq!(picture(&game), before);
    }

    #[test]
    fn a_pass_moves_the_turn_and_the_version() {
        let mut game = started(2);
        let (version, turn) = (game.version(), game.turn());
        let applied = send(&mut game, GameMessage::Pass { seat: 0 }).unwrap();
        assert_eq!(
            applied.event,
            Some(GameEvent::Passed {
                seat: 0,
                ended: None
            })
        );
        assert_eq!((game.version(), game.turn()), (version + 1, turn + 1));
        assert_eq!(game.current_seat, 1);
    }

    #[test]
    fn nothing_is_played_before_the_start() {
        let mut game = waiting(2);
        refused(
            &mut game,
            GameMessage::Pass { seat: 0 },
            ApplyError::GameNotActive,
        );
        refused(
            &mut game,
            GameMessage::Resign { seat: 0 },
            ApplyError::GameNotActiveToResign,
        );
        refused(
            &mut game,
            GameMessage::ForceResign { seat: 1 },
            ApplyError::GameNotActiveToForceResign,
        );
    }

    #[test]
    fn the_sixth_scoreless_turn_ends_the_game_and_is_a_turn_taken() {
        let mut game = started(2);
        for n in 0..5 {
            let seat = n % 2;
            let applied = send(&mut game, GameMessage::Pass { seat }).unwrap();
            assert_eq!(applied.finished, None);
        }
        let (version, turn) = (game.version(), game.turn());
        let applied = send(&mut game, GameMessage::Pass { seat: 1 }).unwrap();
        assert_eq!(applied.finished, Some(Finish::Played));
        assert!(matches!(
            applied.event,
            Some(GameEvent::Passed { ended: Some(_), .. })
        ));
        assert_eq!(game.status, GameStatus::Finished);
        assert_eq!((game.version(), game.turn()), (version + 1, turn + 1));
    }

    /// The seat on turn passes.
    fn pass(game: &mut GameSession) -> Applied {
        let seat = game.current_seat;
        send(game, GameMessage::Pass { seat }).expect("the seat on turn may pass")
    }

    /// The seat on turn places the opening word.
    fn place_opening(game: &mut GameSession) {
        let seat = game.current_seat;
        let rack = rack_of(&['A', 'T']);
        game.seats[seat as usize].set_rack(rack);
        let candidate = opening(game, &rack);
        send(game, GameMessage::Place { seat, candidate }).expect("an opening word is placed");
    }

    /// Passes `count` times, asserting that none ends the game.
    fn pass_without_ending(game: &mut GameSession, count: usize) {
        for n in 0..count {
            assert_eq!(pass(game).finished, None, "pass {n} of {count}");
        }
    }

    #[test]
    fn a_placement_between_passes_restarts_the_scoreless_count() {
        let mut game = started(2);
        pass_without_ending(&mut game, 5);
        place_opening(&mut game);
        pass_without_ending(&mut game, 5);
        assert_eq!(pass(&mut game).finished, Some(Finish::Played));
    }

    #[test]
    fn a_retirement_between_passes_neither_counts_nor_restarts_the_scoreless_count() {
        for timed_out in [false, true] {
            let mut game = started(3);
            pass_without_ending(&mut game, 3);
            let applied = if timed_out {
                game.turn_started_at = NOW - 3601;
                let seat = game.current_seat;
                game.apply(GameCommand::System(SystemMessage::TimeOut { seat }), NOW)
                    .unwrap()
            } else {
                send(&mut game, GameMessage::Resign { seat: 2 }).unwrap()
            };
            assert_eq!(applied.finished, None, "two seats play on");
            pass_without_ending(&mut game, 2);
            assert_eq!(
                pass(&mut game).finished,
                Some(Finish::Played),
                "the sixth pass, timed out: {timed_out}"
            );
        }
    }

    #[test]
    fn the_scoreless_count_survives_a_save_and_a_reload() {
        let mut game = started(2);
        // A placement first, so that the value to keep is not the 0 a game
        // starts with.
        place_opening(&mut game);
        pass_without_ending(&mut game, 3);

        let json = crate::persistence::snapshot_json(&game);
        let mut game = crate::persistence::session_from_snapshot_json(&json).unwrap();

        pass_without_ending(&mut game, 2);
        assert_eq!(pass(&mut game).finished, Some(Finish::Played));
    }

    #[test]
    fn a_snapshot_with_no_last_scoring_turn_is_refused() {
        let json = crate::persistence::snapshot_json(&started(2));
        let mut snapshot: serde_json::Value = serde_json::from_str(&json).unwrap();
        snapshot
            .as_object_mut()
            .unwrap()
            .remove("last_scoring_turn")
            .expect("the snapshot holds the field");

        let error = crate::persistence::session_from_snapshot_json(&snapshot.to_string())
            .expect_err("read as 0, it would end the game early");
        assert!(error.to_string().contains("last_scoring_turn"), "{error}");
    }

    #[test]
    fn exchanges_and_passes_count_alike_towards_the_scoreless_limit() {
        let mut game = started(2);
        for turn in 1..=6 {
            let applied = if turn % 2 == 0 {
                pass(&mut game)
            } else {
                let seat = game.current_seat;
                game.seats[seat as usize].set_rack(rack_of(&['A', 'B', 'C', 'D', 'E', 'F', 'G']));
                let tiles = vec![Tile::Letter(Letter::from('A'))];
                send(&mut game, GameMessage::Exchange { seat, tiles }).unwrap()
            };
            let expected = (turn == 6).then_some(Finish::Played);
            assert_eq!(applied.finished, expected, "scoreless turn {turn}");
        }
    }

    #[test]
    fn an_exchange_keeps_the_rack_and_the_bag_the_same_size_and_moves_the_turn() {
        let mut game = started(2);
        game.seats[0].set_rack(rack_of(&['A', 'B', 'C', 'D', 'E', 'F', 'G']));
        let bag = game.bag().len();
        let tiles = vec![
            Tile::Letter(Letter::from('A')),
            Tile::Letter(Letter::from('B')),
        ];
        let turn = game.turn();

        let applied = send(&mut game, GameMessage::Exchange { seat: 0, tiles }).unwrap();

        assert_eq!(
            applied.event,
            Some(GameEvent::Exchanged {
                seat: 0,
                count: 2,
                ended: None
            })
        );
        assert_eq!(game.seats()[0].rack().count(), 7);
        assert_eq!(game.bag().len(), bag);
        assert_eq!(game.turn(), turn + 1);
    }

    #[test]
    fn an_exchange_naming_a_tile_not_held_is_refused_and_returns_nothing_to_the_bag() {
        let mut game = started(2);
        game.seats[0].set_rack(rack_of(&['A', 'B', 'C', 'D', 'E', 'F', 'G']));
        // The first tile is held and the second is not: nothing may be taken.
        let tiles = vec![
            Tile::Letter(Letter::from('A')),
            Tile::Letter(Letter::from('Z')),
        ];
        refused(
            &mut game,
            GameMessage::Exchange { seat: 0, tiles },
            ApplyError::TilesNotInRack,
        );
    }

    #[test]
    fn an_exchange_for_more_tiles_than_the_bag_holds_is_refused() {
        let mut game = started(2);
        game.seats[0].set_rack(rack_of(&['A', 'B']));
        game.bag = vec![Tile::Letter(Letter::from('X'))];
        let tiles = vec![
            Tile::Letter(Letter::from('A')),
            Tile::Letter(Letter::from('B')),
        ];
        refused(
            &mut game,
            GameMessage::Exchange { seat: 0, tiles },
            ApplyError::BagTooSmall,
        );
    }

    // ---- leaving -----------------------------------------------------------

    #[test]
    fn a_resignation_off_turn_returns_the_rack_and_leaves_the_turn() {
        let mut game = started(3);
        let rack = game.seats()[2].rack().count() as usize;
        let bag = game.bag().len();
        let (version, turn) = (game.version(), game.turn());

        let applied = send(&mut game, GameMessage::Resign { seat: 2 }).unwrap();

        assert_eq!(applied.event, Some(GameEvent::Resigned { seat: 2 }));
        assert_eq!(game.bag().len(), bag + rack);
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        assert_eq!(game.current_seat, 0, "seat 0 is still on turn");
    }

    #[test]
    fn an_engines_resignation_records_the_time_it_took_to_choose() {
        let mut game = started(2);
        game.apply_measured(
            GameCommand::sent_by(crate::game_state::anyone(), GameMessage::Resign { seat: 0 }),
            NOW,
            Some(1234),
        )
        .unwrap();
        assert_eq!(game.moves.last().unwrap().elapsed_us, Some(1234));
    }

    #[test]
    fn a_resignation_by_the_seat_on_turn_hands_the_turn_on_and_takes_none() {
        let mut game = started(3);
        let turn = game.turn();
        send(&mut game, GameMessage::Resign { seat: 0 }).unwrap();
        assert_eq!((game.turn(), game.current_seat), (turn, 1));
    }

    #[test]
    fn resigning_twice_and_resigning_an_unknown_seat_are_refused() {
        let mut game = started(3);
        send(&mut game, GameMessage::Resign { seat: 2 }).unwrap();
        refused(
            &mut game,
            GameMessage::Resign { seat: 2 },
            ApplyError::SeatNotPlaying { seat: 2 },
        );
        refused(
            &mut game,
            GameMessage::Resign { seat: 9 },
            ApplyError::UnknownSeat { seat: 9 },
        );
    }

    #[test]
    fn the_last_seat_standing_wins_and_the_game_is_played_out() {
        let mut game = started(2);
        let applied = send(&mut game, GameMessage::Resign { seat: 1 }).unwrap();
        assert_eq!(applied.finished, Some(Finish::Played));
        assert_eq!(game.winner_seat, Some(0));
    }

    #[test]
    fn a_force_resignation_leaves_the_turn_and_never_takes_the_creators_seat() {
        let mut game = started(3);
        let (version, turn) = (game.version(), game.turn());
        let applied = send(&mut game, GameMessage::ForceResign { seat: 2 }).unwrap();
        assert_eq!(applied.event, Some(GameEvent::ForceResigned { seat: 2 }));
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        refused(
            &mut game,
            GameMessage::ForceResign { seat: 0 },
            ApplyError::CreatorSeatProtected,
        );
    }

    #[test]
    fn an_abort_ends_a_game_in_play_with_no_finish_and_a_second_is_refused() {
        let mut game = started(2);
        let version = game.version();
        let applied = send(&mut game, GameMessage::Abort).unwrap();
        assert_eq!(applied.event, Some(GameEvent::Aborted));
        assert_eq!(applied.finished, None, "an abort settles no ratings");
        assert_eq!(game.status, GameStatus::Aborted);
        assert_eq!((game.version(), game.turn()), (version + 1, 0));
        refused(&mut game, GameMessage::Abort, ApplyError::GameOver);
    }

    // ---- chat --------------------------------------------------------------

    #[test]
    fn chat_moves_the_version_and_not_the_turn_and_records_the_seats_name() {
        let mut game = started(2);
        let (version, turn) = (game.version(), game.turn());
        let applied = game
            .apply(
                GameCommand::sent_by(
                    PlayerId("bob".into()),
                    GameMessage::ChatPosted {
                        body: "  gg ".into(),
                    },
                ),
                NOW,
            )
            .unwrap();
        assert_eq!(
            applied.event,
            Some(GameEvent::ChatPosted {
                player: PlayerId("bob".into())
            })
        );
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        assert_eq!(game.messages[0].posted(), Some(("bob", "Seat 1", "gg")));
        assert_eq!(game.messages[0].created_at, NOW);
    }

    #[test]
    fn chat_is_refused_for_a_stranger_and_for_a_bad_body() {
        let mut game = started(2);
        let mut try_chat = |sender: &str, body: String| {
            let before = picture(&game);
            let result = game.apply(
                GameCommand::sent_by(
                    PlayerId(sender.to_string()),
                    GameMessage::ChatPosted { body },
                ),
                NOW,
            );
            assert_eq!(picture(&game), before);
            result.unwrap_err()
        };
        assert_eq!(try_chat("mallory", "hi".into()), ApplyError::NotSeated);
        assert_eq!(try_chat("bob", "   ".into()), ApplyError::ChatEmpty);
        let limit = MAX_CHAT_MESSAGE_LEN;
        assert_eq!(
            try_chat("bob", "x".repeat(limit + 1)),
            ApplyError::ChatTooLong { length: limit + 1 }
        );
    }

    #[test]
    fn a_body_of_exactly_the_limit_is_accepted() {
        let mut game = started(2);
        let body = "x".repeat(MAX_CHAT_MESSAGE_LEN);
        game.apply(
            GameCommand::sent_by(PlayerId("bob".into()), GameMessage::ChatPosted { body }),
            NOW,
        )
        .expect("the limit itself is allowed");
    }

    // ---- the server's own messages -----------------------------------------

    #[test]
    fn a_time_out_retires_the_seat_on_turn_and_hands_the_turn_on_taking_none() {
        let mut game = started(3);
        game.turn_started_at = NOW - 3601;
        let (version, turn) = (game.version(), game.turn());
        let applied = game
            .apply(GameCommand::System(SystemMessage::TimeOut { seat: 0 }), NOW)
            .unwrap();
        assert_eq!(applied.event, Some(GameEvent::TimedOut { seat: 0 }));
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        assert_eq!(game.current_seat, 1);
        assert!(game.seats()[0].has_left());
    }

    #[test]
    fn a_time_out_one_second_early_or_for_the_wrong_seat_is_refused() {
        let mut game = started(3);
        let time_out = |game: &mut GameSession, seat: u8| {
            let before = picture(game);
            let error = game
                .apply(GameCommand::System(SystemMessage::TimeOut { seat }), NOW)
                .unwrap_err();
            assert_eq!(picture(game), before);
            error
        };
        game.turn_started_at = NOW - 3599;
        assert_eq!(time_out(&mut game, 0), ApplyError::NotOverdue);
        game.turn_started_at = NOW - 3601;
        assert_eq!(time_out(&mut game, 1), ApplyError::NotYourTurn { seat: 1 });
    }

    #[test]
    fn an_admin_abort_in_play_aborts_the_game_with_no_result_and_only_once() {
        let mut game = started(2);
        let (version, turn) = (game.version(), game.turn());
        let applied = game
            .apply(GameCommand::System(SystemMessage::AdminAbort), NOW)
            .unwrap();
        assert_eq!(applied.event, Some(GameEvent::Aborted));
        assert_eq!(applied.finished, None, "an abort settles no ratings");
        assert_eq!(game.status, GameStatus::Aborted);
        assert_eq!(game.winner_seat, None);
        assert_eq!((game.version(), game.turn()), (version + 1, turn));
        assert_eq!(game.ended_at, Some(NOW));
        let record = game.moves.last().unwrap();
        assert_eq!(record.move_type, "abort");
        assert_eq!(record.description, "Game aborted by an administrator");
        let again = game.apply(GameCommand::System(SystemMessage::AdminAbort), NOW);
        assert_eq!(again.unwrap_err(), ApplyError::GameOver);
        assert_eq!(game.version(), version + 1);
    }

    #[test]
    fn a_reminder_is_recorded_once_per_turn_and_moves_no_counter() {
        let mut game = started(2);
        let (version, turn) = (game.version(), game.turn());
        let applied = game
            .apply(
                GameCommand::System(SystemMessage::ReminderSent { seat: 0 }),
                NOW,
            )
            .unwrap();
        assert_eq!(applied.event, Some(GameEvent::ReminderSent { seat: 0 }));
        assert_eq!(applied.version, version, "nobody is shown anything");
        assert_eq!((game.version(), game.turn()), (version, turn));
        assert_eq!(game.seats()[0].reminder_sent_turn, Some(turn));
        let again = game.apply(
            GameCommand::System(SystemMessage::ReminderSent { seat: 0 }),
            NOW,
        );
        assert_eq!(
            again.unwrap_err(),
            ApplyError::ReminderAlreadySent { seat: 0 }
        );
    }

    /// `reminder_sent_turn` still says *a reminder was sent for this seat's
    /// current turn* when a resignation hands the turn on without moving `turn`:
    /// each seat has its own mark, and one seat is on turn at one value of
    /// `turn` only.
    #[test]
    fn a_reminder_is_still_once_for_each_seats_turn_when_a_resignation_hands_the_turn_on() {
        let mut game = started(3);
        let remind = |game: &mut GameSession, seat: u8| {
            game.apply(
                GameCommand::System(SystemMessage::ReminderSent { seat }),
                NOW,
            )
        };
        remind(&mut game, 0).unwrap();
        send_as(&mut game, "alice", GameMessage::Resign { seat: 0 });
        assert_eq!((game.turn(), game.current_seat), (0, 1), "turn handed on");
        // The seat now on turn has had no reminder for its turn, though `turn`
        // is the value the first seat's mark holds.
        assert_eq!(game.seats()[1].reminder_sent_turn, None);
        remind(&mut game, 1).unwrap();
        assert_eq!(
            remind(&mut game, 1).unwrap_err(),
            ApplyError::ReminderAlreadySent { seat: 1 }
        );
        // It passes, and the next seat has its own.
        send_as(&mut game, "bob", GameMessage::Pass { seat: 1 });
        assert_eq!((game.turn(), game.current_seat), (1, 2));
        remind(&mut game, 2).unwrap();
    }

    /// 71-03: a rename changes nothing in the game but its version, which moves
    /// by one, in every state; the event names the player and not the name.
    #[test]
    fn a_rename_changes_nothing_in_the_game_but_its_version() {
        let renamed = || {
            GameCommand::System(SystemMessage::UpdateUserDetails {
                player: PlayerId("bob".into()),
            })
        };
        for (name, mut game) in [
            ("waiting", waiting(2)),
            ("active", started(2)),
            ("finished", finished()),
            ("aborted", {
                let mut game = waiting(2);
                send(&mut game, GameMessage::CallOff).unwrap();
                game
            }),
        ] {
            let before = picture(&game);
            let applied = game.apply(renamed(), NOW).unwrap();
            let after = picture(&game);
            assert_eq!(after.0, before.0 + 1, "{name}: the version moves by one");
            let rest = |p: &(i64, i64, GameStatus, u8, Vec<Rack>, usize, usize, usize)| {
                (p.1, p.2, p.3, p.4.clone(), p.5, p.6, p.7)
            };
            assert_eq!(rest(&after), rest(&before), "{name}: nothing else changes");
            let event = applied.event.expect("a rename is a change");
            assert_eq!(event.kind(), "user_details_updated");
            assert_eq!(
                event.to_dto(&game),
                Some(GameEventDto::UserDetailsUpdated {
                    player: "bob".into()
                })
            );
            assert_eq!(applied.finished, None, "{name}");
        }
    }

    /// TIME-3: the pre-check the one-game expiry makes agrees with `apply`: a
    /// turn is overdue only once it *exceeds* the limit, so the check sends no
    /// `TimeOut` that `apply` would refuse.
    #[test]
    fn a_turn_is_overdue_only_when_it_exceeds_the_limit() {
        let mut game = started(2);
        game.turn_started_at = NOW - 3600;
        assert!(!game.is_turn_overdue_at(NOW), "at exactly the limit");
        game.turn_started_at = NOW - 3601;
        assert!(game.is_turn_overdue_at(NOW));
        assert!(
            game.apply(GameCommand::System(SystemMessage::TimeOut { seat: 0 }), NOW)
                .is_ok()
        );
        let mut waiting = waiting(2);
        waiting.turn_started_at = NOW - 9999;
        assert!(!waiting.is_turn_overdue_at(NOW), "only a game in play");
    }

    // ---- every score change is a move record ----------------------------------

    /// A seat's score is the sum of its records' `score_delta`, whatever ended
    /// the game, and the finishing turn's event carries one adjustment for
    /// each seat the rack adjustment changes (71-05b, *Every score change is a
    /// move record*).
    fn assert_scores_are_the_sum_of_the_records(game: &GameSession) {
        for seat in game.seats() {
            let sum: i32 = game
                .moves
                .iter()
                .filter(|record| record.seat_number == seat.number)
                .map(|record| record.score_delta)
                .sum();
            assert_eq!(seat.score(), sum, "seat {}", seat.number);
        }
    }

    fn adjustment_records(game: &GameSession) -> Vec<(u8, i32)> {
        game.moves
            .iter()
            .filter(|record| record.move_type == "rack_adjustment")
            .map(|record| (record.seat_number, record.score_delta))
            .collect()
    }

    #[test]
    fn going_out_carries_one_adjustment_for_each_seat_it_changes_and_each_is_a_record() {
        let mut game = started(3);
        let out = rack_of(&['A', 'T']);
        game.seats[0].set_rack(out);
        // Q and Z are worth ten each: the seat that goes out is given 20.
        game.seats[1].set_rack(rack_of(&['Q']));
        game.seats[2].set_rack(rack_of(&['Z']));
        game.bag.clear();
        let candidate = opening(&game, &out);

        let applied = send(&mut game, GameMessage::Place { seat: 0, candidate }).unwrap();
        let Some(GameEvent::Placed {
            score,
            ended: Some(ended),
            ..
        }) = applied.event
        else {
            panic!("the placement ended the game: {:?}", applied.event);
        };
        let carried: Vec<(u8, i32)> = ended
            .adjustments
            .iter()
            .map(|adjustment| (adjustment.seat, adjustment.score_delta))
            .collect();
        assert_eq!(carried, [(0, 20), (1, -10), (2, -10)]);
        assert_eq!(adjustment_records(&game), carried, "one record for each");
        assert_scores_are_the_sum_of_the_records(&game);
        assert_eq!(game.seats()[0].score(), score + 20);
        assert_eq!(game.seats()[1].score(), -10);
    }

    /// A seat the adjustment leaves as it was gets no record: opponents holding
    /// only a blank (worth nothing) change nobody's score.
    #[test]
    fn an_adjustment_that_changes_no_score_carries_and_records_nothing() {
        let mut game = started(2);
        let out = rack_of(&['A', 'T']);
        game.seats[0].set_rack(out);
        let blank_only = Rack {
            blanks: 1,
            ..Rack::default()
        };
        game.seats[1].set_rack(blank_only);
        game.bag.clear();
        let candidate = opening(&game, &out);

        let applied = send(&mut game, GameMessage::Place { seat: 0, candidate }).unwrap();
        let Some(GameEvent::Placed {
            ended: Some(ended), ..
        }) = applied.event
        else {
            panic!("the placement ended the game");
        };
        assert!(ended.adjustments.is_empty(), "{:?}", ended.adjustments);
        assert!(adjustment_records(&game).is_empty());
        assert_scores_are_the_sum_of_the_records(&game);
    }

    #[test]
    fn the_scoreless_limit_carries_a_deduction_for_each_seat_still_holding_tiles() {
        let mut game = started(3);
        // Carol leaves; her tiles went back to the bag and her score is frozen.
        send(&mut game, GameMessage::Resign { seat: 2 }).unwrap();
        game.seats[0].set_rack(rack_of(&['Q', 'A']));
        game.seats[1].set_rack(rack_of(&['Z']));
        // Six scoreless turns in a row end it.
        let mut ended = None;
        for turn in 0..6 {
            let seat = game.current_seat;
            let applied = send(&mut game, GameMessage::Pass { seat }).unwrap();
            if let Some(GameEvent::Passed { ended: end, .. }) = applied.event {
                ended = end;
            }
            assert_eq!(ended.is_some(), turn == 5, "only the sixth ends it");
        }
        let ended = ended.expect("the sixth scoreless turn ended the game");
        let carried: Vec<(u8, i32)> = ended
            .adjustments
            .iter()
            .map(|adjustment| (adjustment.seat, adjustment.score_delta))
            .collect();
        assert_eq!(
            carried,
            [(0, -11), (1, -10)],
            "nobody went out, and Carol left"
        );
        assert_eq!(adjustment_records(&game), carried);
        assert_scores_are_the_sum_of_the_records(&game);
    }

    // ---- the table: every arm ----------------------------------------------

    /// One game for each state a row needs, and the commands as rows.
    fn finished() -> GameSession {
        let mut game = started(2);
        send(&mut game, GameMessage::Resign { seat: 1 }).unwrap();
        assert_eq!(game.status, GameStatus::Finished);
        game
    }

    fn lookup_of(name: &str, player: Option<&str>) -> Resolved {
        Resolved {
            player: player.map(|player| PlayerId(player.to_string())),
            display_name: name.to_string(),
            engine_id: None,
        }
    }

    /// A waiting game with Alice (0), Bob (1) and, as seat id 2, a seat of the
    /// kind asked: `"open"`, `"name"` (addressed to Carol) or `"email"`.
    fn waiting_with_a_third(kind: &str) -> GameSession {
        let mut game = waiting(2);
        let (seat, lookup) = match kind {
            "name" => (
                game_wire::NewSeat::ByName {
                    display_name: "Carol".to_string(),
                },
                lookup_of("Carol", Some("carol")),
            ),
            "email" => (
                game_wire::NewSeat::ByEmail {
                    email: "c@example.com".to_string(),
                },
                lookup_of("Invited player", None),
            ),
            _ => (game_wire::NewSeat::Open, lookup_of("Open seat", None)),
        };
        game.apply(
            GameCommand::sent_by(
                PlayerId("alice".to_string()),
                GameMessage::SeatAdded { seat },
            )
            .resolving(lookup),
            NOW,
        )
        .unwrap();
        game
    }

    fn accepted_by_link(seat: SeatId, who: &str) -> GameCommand {
        GameCommand::System(SystemMessage::LinkAccepted {
            seat,
            by: PlayerId(who.to_string()),
            display_name: who.to_string(),
        })
    }

    fn by(sender: &str, message: GameMessage) -> GameCommand {
        GameCommand::sent_by(PlayerId(sender.to_string()), message)
    }

    /// **71-03's table, one row for every arm of `GameCommand`**, `Player` and
    /// `System`: an accepted one moves `version` by one, except `Hide` and
    /// `ReminderSent`, which move it by nothing, and a `KeepRequested` or a second
    /// `Start` on a game Active or Finished, which succeed saying
    /// `GameAlreadyStarted` and change nothing. Written from 71-03's list of
    /// messages, so a new arm that is not a row fails the exhaustive match
    /// below at compile time.
    #[test]
    fn every_command_arm_moves_the_version_by_one_or_by_nothing() {
        let mut played = started(2);
        let rack = rack_of(&['A', 'T']);
        played.seats[0].set_rack(rack);
        played.bag = vec![Tile::Letter(Letter::from('X')); 20];
        let candidate = opening(&played, &rack);

        let mut exchange = started(2);
        exchange.seats[0].set_rack(rack_of(&['A', 'B', 'C', 'D', 'E', 'F', 'G']));
        let spare_tiles = vec![Tile::Letter(Letter::from('A'))];

        let mut overdue = started(3);
        overdue.turn_started_at = NOW - 3601;

        // (the arm, its game, the command, the move of `version`)
        let rows: Vec<(&str, GameSession, GameCommand, i64)> = vec![
            (
                "Place",
                played,
                by("alice", GameMessage::Place { seat: 0, candidate }),
                1,
            ),
            (
                "Pass",
                started(3),
                by("alice", GameMessage::Pass { seat: 0 }),
                1,
            ),
            (
                "Exchange",
                exchange,
                by(
                    "alice",
                    GameMessage::Exchange {
                        seat: 0,
                        tiles: spare_tiles,
                    },
                ),
                1,
            ),
            (
                "Resign",
                started(3),
                by("carol", GameMessage::Resign { seat: 2 }),
                1,
            ),
            (
                "ForceResign",
                started(3),
                by("alice", GameMessage::ForceResign { seat: 2 }),
                1,
            ),
            ("Abort", started(2), by("alice", GameMessage::Abort), 1),
            ("CallOff", waiting(2), by("alice", GameMessage::CallOff), 1),
            (
                "EditionChanged",
                waiting(2),
                by(
                    "alice",
                    GameMessage::EditionChanged {
                        variant: "german".into(),
                    },
                ),
                1,
            ),
            (
                "MoveTimeLimitChanged",
                waiting(2),
                by(
                    "alice",
                    GameMessage::MoveTimeLimitChanged {
                        move_time_limit_seconds: 7200,
                    },
                ),
                1,
            ),
            ("Start", waiting(2), by("alice", GameMessage::Start), 1),
            (
                "ChatPosted",
                started(2),
                by("bob", GameMessage::ChatPosted { body: "hi".into() }),
                1,
            ),
            (
                "SeatAdded, own",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatAdded {
                        seat: game_wire::NewSeat::Own,
                    },
                )
                .resolving(lookup_of("Alice", None)),
                1,
            ),
            (
                "SeatAdded, bot",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatAdded {
                        seat: game_wire::NewSeat::Bot {
                            player: PlayerId("bot".into()),
                        },
                    },
                )
                .resolving(Resolved {
                    player: Some(PlayerId("bot".into())),
                    display_name: "Greedy".into(),
                    engine_id: Some("greedy-v1".into()),
                }),
                1,
            ),
            (
                "SeatAdded, by name",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatAdded {
                        seat: game_wire::NewSeat::ByName {
                            display_name: "Carol".into(),
                        },
                    },
                )
                .resolving(lookup_of("Carol", Some("carol"))),
                1,
            ),
            (
                "SeatAdded, by email",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatAdded {
                        seat: game_wire::NewSeat::ByEmail {
                            email: "c@example.com".into(),
                        },
                    },
                )
                .resolving(lookup_of("Invited player", None)),
                1,
            ),
            (
                "SeatAdded, open",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatAdded {
                        seat: game_wire::NewSeat::Open,
                    },
                )
                .resolving(lookup_of("Open seat", None)),
                1,
            ),
            (
                "InvitationAccepted",
                waiting_with_a_third("open"),
                by("carol", GameMessage::InvitationAccepted { seat: SeatId(2) })
                    .resolving(lookup_of("Carol", None)),
                1,
            ),
            (
                "InvitationDeclined",
                waiting_with_a_third("name"),
                by("carol", GameMessage::InvitationDeclined { seat: SeatId(2) }),
                1,
            ),
            (
                "SeatWithdrawn",
                waiting_with_a_third("open"),
                by("alice", GameMessage::SeatWithdrawn { seat: SeatId(2) }),
                1,
            ),
            (
                "SeatsSwapped",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatsSwapped {
                        a: SeatId(0),
                        b: SeatId(1),
                    },
                ),
                1,
            ),
            (
                "KeepRequested, waiting",
                waiting(2),
                by("alice", GameMessage::KeepRequested),
                1,
            ),
            (
                "Hide",
                finished(),
                by(
                    "bob",
                    GameMessage::Hide {
                        seat: Some(SeatId(1)),
                    },
                ),
                0,
            ),
            (
                "System LinkAccepted",
                waiting_with_a_third("email"),
                accepted_by_link(SeatId(2), "carol"),
                1,
            ),
            (
                "System LinkDeclined",
                waiting_with_a_third("email"),
                GameCommand::System(SystemMessage::LinkDeclined { seat: SeatId(2) }),
                1,
            ),
            (
                "System AccountDeleted",
                waiting(2),
                GameCommand::System(SystemMessage::AccountDeleted {
                    player: PlayerId("bob".into()),
                }),
                1,
            ),
            (
                "System UpdateUserDetails",
                started(2),
                GameCommand::System(SystemMessage::UpdateUserDetails {
                    player: PlayerId("bob".into()),
                }),
                1,
            ),
            (
                "System TimeOut",
                overdue,
                GameCommand::System(SystemMessage::TimeOut { seat: 0 }),
                1,
            ),
            (
                "System AdminAbort",
                started(2),
                GameCommand::System(SystemMessage::AdminAbort),
                1,
            ),
            (
                "System ReminderSent",
                started(2),
                GameCommand::System(SystemMessage::ReminderSent { seat: 0 }),
                0,
            ),
            // A success that says so and changes nothing.
            (
                "Start on Active",
                started(2),
                by("alice", GameMessage::Start),
                0,
            ),
            (
                "Start on Finished",
                finished(),
                by("alice", GameMessage::Start),
                0,
            ),
            (
                "KeepRequested on Active",
                started(2),
                by("alice", GameMessage::KeepRequested),
                0,
            ),
            (
                "KeepRequested on Finished",
                finished(),
                by("alice", GameMessage::KeepRequested),
                0,
            ),
        ];

        // The match is exhaustive over both enums: an arm added without a row
        // above does not compile here.
        fn every_arm_is_named(command: &GameCommand) -> &'static str {
            match command {
                GameCommand::Player { message, .. } => match message {
                    GameMessage::Place { .. } => "Place",
                    GameMessage::Pass { .. } => "Pass",
                    GameMessage::Exchange { .. } => "Exchange",
                    GameMessage::Resign { .. } => "Resign",
                    GameMessage::ForceResign { .. } => "ForceResign",
                    GameMessage::Abort => "Abort",
                    GameMessage::CallOff => "CallOff",
                    GameMessage::EditionChanged { .. } => "EditionChanged",
                    GameMessage::MoveTimeLimitChanged { .. } => "MoveTimeLimitChanged",
                    GameMessage::SeatAdded { .. } => "SeatAdded",
                    GameMessage::InvitationAccepted { .. } => "InvitationAccepted",
                    GameMessage::InvitationDeclined { .. } => "InvitationDeclined",
                    GameMessage::SeatWithdrawn { .. } => "SeatWithdrawn",
                    GameMessage::KeepRequested => "KeepRequested",
                    GameMessage::Start => "Start",
                    GameMessage::SeatsSwapped { .. } => "SeatsSwapped",
                    GameMessage::ChatPosted { .. } => "ChatPosted",
                    GameMessage::Hide { .. } => "Hide",
                },
                GameCommand::System(message) => match message {
                    SystemMessage::LinkAccepted { .. } => "System LinkAccepted",
                    SystemMessage::LinkDeclined { .. } => "System LinkDeclined",
                    SystemMessage::AccountDeleted { .. } => "System AccountDeleted",
                    SystemMessage::TimeOut { .. } => "System TimeOut",
                    SystemMessage::AdminAbort => "System AdminAbort",
                    SystemMessage::ReminderSent { .. } => "System ReminderSent",
                    SystemMessage::UpdateUserDetails { .. } => "System UpdateUserDetails",
                },
            }
        }
        let mut arms_seen = std::collections::BTreeSet::new();
        for (name, mut game, command, moves) in rows {
            arms_seen.insert(every_arm_is_named(&command).to_string());
            let before = game.version();
            let applied = game
                .apply(command, NOW)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(game.version(), before + moves, "{name}");
            assert_eq!(applied.version, game.version(), "{name}");
            if moves == 0 && name.contains(" on ") {
                assert_eq!(applied.info, Some(InfoReason::GameAlreadyStarted), "{name}");
                assert_eq!(applied.event, None, "{name}: nothing is logged");
            }
        }
        // 18 messages a player sends, 7 the server issues, and every one a row.
        assert_eq!(arms_seen.len(), 18 + 7, "{arms_seen:?}");
    }

    /// The other half of the table: a refused message of each arm changes
    /// nothing, version included.
    #[test]
    fn a_refused_message_of_every_arm_changes_nothing() {
        let aborted = {
            let mut game = waiting(2);
            send(&mut game, GameMessage::CallOff).unwrap();
            game
        };
        let rack = rack_of(&['A', 'T']);
        let mut played = started(2);
        played.seats[0].set_rack(rack);
        let candidate = opening(&played, &rack);

        let rows: Vec<(&str, GameSession, GameCommand)> = vec![
            (
                "Place out of turn",
                {
                    let mut game = started(2);
                    game.seats[1].set_rack(rack);
                    game
                },
                by("bob", GameMessage::Place { seat: 1, candidate }),
            ),
            (
                "Pass off turn",
                started(2),
                by("bob", GameMessage::Pass { seat: 1 }),
            ),
            (
                "Exchange of a tile not held",
                {
                    let mut game = started(2);
                    game.seats[0].set_rack(rack_of(&['A', 'B', 'C', 'D', 'E', 'F', 'G']));
                    game
                },
                by(
                    "alice",
                    GameMessage::Exchange {
                        seat: 0,
                        tiles: vec![Tile::Letter(Letter::from('Z'))],
                    },
                ),
            ),
            (
                "Resign of an unknown seat",
                started(2),
                by("alice", GameMessage::Resign { seat: 9 }),
            ),
            (
                "ForceResign of the creator's seat",
                started(3),
                by("alice", GameMessage::ForceResign { seat: 0 }),
            ),
            (
                "Abort of a finished game",
                finished(),
                by("alice", GameMessage::Abort),
            ),
            (
                "Abort of a game not started",
                waiting(2),
                by("alice", GameMessage::Abort),
            ),
            (
                "CallOff after the start",
                started(2),
                by("alice", GameMessage::CallOff),
            ),
            (
                "EditionChanged to no edition",
                waiting(2),
                by(
                    "alice",
                    GameMessage::EditionChanged {
                        variant: "klingon".into(),
                    },
                ),
            ),
            (
                "MoveTimeLimitChanged to ten seconds",
                waiting(2),
                by(
                    "alice",
                    GameMessage::MoveTimeLimitChanged {
                        move_time_limit_seconds: 10,
                    },
                ),
            ),
            (
                "Start of an aborted game",
                aborted.clone(),
                by("alice", GameMessage::Start),
            ),
            (
                "ChatPosted, blank",
                started(2),
                by("alice", GameMessage::ChatPosted { body: "  ".into() }),
            ),
            (
                "SeatAdded after the start",
                started(2),
                by(
                    "alice",
                    GameMessage::SeatAdded {
                        seat: game_wire::NewSeat::Open,
                    },
                )
                .resolving(lookup_of("Open seat", None)),
            ),
            (
                "InvitationAccepted after the start",
                started(2),
                by("carol", GameMessage::InvitationAccepted { seat: SeatId(1) })
                    .resolving(lookup_of("Carol", None)),
            ),
            (
                "InvitationDeclined by a stranger",
                waiting_with_a_third("name"),
                by("dave", GameMessage::InvitationDeclined { seat: SeatId(2) }),
            ),
            (
                "SeatWithdrawn after the start",
                started(2),
                by("alice", GameMessage::SeatWithdrawn { seat: SeatId(1) }),
            ),
            (
                "SeatsSwapped after the start",
                started(2),
                by(
                    "alice",
                    GameMessage::SeatsSwapped {
                        a: SeatId(0),
                        b: SeatId(1),
                    },
                ),
            ),
            (
                "KeepRequested on an aborted game",
                aborted,
                by("alice", GameMessage::KeepRequested),
            ),
            (
                "Hide of a game in play",
                started(2),
                by(
                    "bob",
                    GameMessage::Hide {
                        seat: Some(SeatId(1)),
                    },
                ),
            ),
            (
                "System LinkAccepted to an unknown seat",
                waiting(2),
                accepted_by_link(SeatId(9), "carol"),
            ),
            (
                "System LinkDeclined of an open seat",
                waiting_with_a_third("open"),
                GameCommand::System(SystemMessage::LinkDeclined { seat: SeatId(2) }),
            ),
            (
                "System TimeOut that is not overdue",
                started(2),
                GameCommand::System(SystemMessage::TimeOut { seat: 0 }),
            ),
            (
                "System AdminAbort of a finished game",
                finished(),
                GameCommand::System(SystemMessage::AdminAbort),
            ),
            (
                "System ReminderSent to a waiting game",
                waiting(2),
                GameCommand::System(SystemMessage::ReminderSent { seat: 0 }),
            ),
        ];
        for (name, mut game, command) in rows {
            let before = picture(&game);
            let result = game.apply(command, NOW);
            assert!(result.is_err(), "{name} should be refused");
            assert_eq!(picture(&game), before, "{name}: a refusal changes nothing");
        }
    }

    /// 71-03's *Which changes move which counter*, row by row: `turn` counts the
    /// turns taken, a word, a pass or an exchange, and no other change moves
    /// it: not the start, which leaves it at 0, and not a resignation,
    /// force-resign or timeout, even one that hands the turn on (undo and redo,
    /// the table's other row, are not built). Who is on turn is `current_seat`.
    #[test]
    fn turn_moves_on_a_place_a_pass_and_an_exchange_and_on_no_other_change() {
        let rack = rack_of(&['A', 'T']);
        let mut played = started(2);
        played.seats[0].set_rack(rack);
        played.bag = vec![Tile::Letter(Letter::from('X')); 20];
        let candidate = opening(&played, &rack);
        let mut exchange = started(2);
        exchange.seats[0].set_rack(rack_of(&['A', 'B', 'C', 'D', 'E', 'F', 'G']));
        let hidden = finished();
        let hidden_seat = hidden.seats()[1].id;

        let mut overdue = started(3);
        overdue.turn_started_at = NOW - 3601;

        // (the change, its game, the command, the move of `turn`)
        let rows: Vec<(&str, GameSession, GameCommand, i64)> = vec![
            ("the start", waiting(2), by("alice", GameMessage::Start), 0),
            (
                "a resignation by the seat on turn, which hands the turn on",
                started(3),
                by("alice", GameMessage::Resign { seat: 0 }),
                0,
            ),
            (
                "a force-resign of the seat on turn, which hands the turn on",
                {
                    let mut game = started(3);
                    game.current_seat = 1;
                    game
                },
                by("alice", GameMessage::ForceResign { seat: 1 }),
                0,
            ),
            (
                "a timeout of the seat on turn, which hands the turn on",
                overdue,
                GameCommand::System(SystemMessage::TimeOut { seat: 0 }),
                0,
            ),
            (
                "a rename",
                started(2),
                GameCommand::System(SystemMessage::UpdateUserDetails {
                    player: PlayerId("bob".into()),
                }),
                0,
            ),
            (
                "a word placed",
                played,
                by("alice", GameMessage::Place { seat: 0, candidate }),
                1,
            ),
            (
                "a pass",
                started(3),
                by("alice", GameMessage::Pass { seat: 0 }),
                1,
            ),
            (
                "an exchange",
                exchange,
                by(
                    "alice",
                    GameMessage::Exchange {
                        seat: 0,
                        tiles: vec![Tile::Letter(Letter::from('A'))],
                    },
                ),
                1,
            ),
            (
                "a chat message",
                started(2),
                by("bob", GameMessage::ChatPosted { body: "hi".into() }),
                0,
            ),
            (
                "a resignation off turn",
                started(3),
                by("carol", GameMessage::Resign { seat: 2 }),
                0,
            ),
            (
                "a force-resign off turn",
                started(3),
                by("alice", GameMessage::ForceResign { seat: 2 }),
                0,
            ),
            ("an abort", started(2), by("alice", GameMessage::Abort), 0),
            (
                "an admin abort",
                started(2),
                GameCommand::System(SystemMessage::AdminAbort),
                0,
            ),
            (
                "a reminder",
                started(2),
                GameCommand::System(SystemMessage::ReminderSent { seat: 0 }),
                0,
            ),
            (
                "a hide",
                hidden,
                by(
                    "bob",
                    GameMessage::Hide {
                        seat: Some(hidden_seat),
                    },
                ),
                0,
            ),
            (
                "a keep before the start",
                waiting(2),
                by("alice", GameMessage::KeepRequested),
                0,
            ),
            (
                "a seat added",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatAdded {
                        seat: game_wire::NewSeat::Open,
                    },
                )
                .resolving(lookup_of("Open seat", None)),
                0,
            ),
            (
                "a seat withdrawn",
                waiting_with_a_third("open"),
                by("alice", GameMessage::SeatWithdrawn { seat: SeatId(2) }),
                0,
            ),
            (
                "seats swapped",
                waiting(2),
                by(
                    "alice",
                    GameMessage::SeatsSwapped {
                        a: SeatId(0),
                        b: SeatId(1),
                    },
                ),
                0,
            ),
            (
                "an invitation accepted",
                waiting_with_a_third("open"),
                by("carol", GameMessage::InvitationAccepted { seat: SeatId(2) })
                    .resolving(lookup_of("Carol", None)),
                0,
            ),
            (
                "an invitation declined",
                waiting_with_a_third("name"),
                by("carol", GameMessage::InvitationDeclined { seat: SeatId(2) }),
                0,
            ),
            (
                "an invitation accepted by its link",
                waiting_with_a_third("email"),
                accepted_by_link(SeatId(2), "carol"),
                0,
            ),
            (
                "an invitation declined by its link",
                waiting_with_a_third("email"),
                GameCommand::System(SystemMessage::LinkDeclined { seat: SeatId(2) }),
                0,
            ),
            (
                "a deleted account's seats released",
                waiting(2),
                GameCommand::System(SystemMessage::AccountDeleted {
                    player: PlayerId("bob".into()),
                }),
                0,
            ),
        ];
        for (name, mut game, command, moves) in rows {
            let before = game.turn();
            game.apply(command, NOW)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(game.turn(), before + moves, "{name}");
        }

        // The start leaves the counter at 0 and a departure leaves it where it
        // was, while the seat on turn is its own state and does move.
        assert_eq!(started(2).turn(), 0);
        for (name, leave) in [
            (
                "a resignation",
                by("alice", GameMessage::Resign { seat: 0 }),
            ),
            (
                "a force-resign",
                by("alice", GameMessage::ForceResign { seat: 1 }),
            ),
        ] {
            let mut game = started(3);
            game.current_seat = if name == "a resignation" { 0 } else { 1 };
            game.apply(leave, NOW).unwrap();
            assert_eq!(game.turn(), 0, "{name}");
            assert_eq!(
                game.current_seat,
                if name == "a resignation" { 1 } else { 2 },
                "{name} hands the turn to the next seat that plays"
            );
        }
    }

    /// A turn that ends the game is a turn taken: a word that goes out and the
    /// sixth scoreless turn move `turn` like any other.
    #[test]
    fn a_turn_that_ends_the_game_is_a_turn_taken() {
        let mut game = started(2);
        for count in 1..=6i64 {
            let seat = game.current_seat;
            let sender = ["alice", "bob"][seat as usize];
            game.apply(by(sender, GameMessage::Pass { seat }), NOW)
                .unwrap();
            assert_eq!(game.turn(), count);
        }
        assert_eq!(game.status, GameStatus::Finished);

        // A word that empties the rack with the bag empty goes out and ends the
        // game, and is a turn taken as well.
        let mut game = started(2);
        let out = rack_of(&['A', 'T']);
        game.seats[0].set_rack(out);
        game.seats[1].set_rack(rack_of(&['Q']));
        game.bag.clear();
        let candidate = opening(&game, &out);
        let before = game.turn();
        send(&mut game, GameMessage::Place { seat: 0, candidate }).unwrap();
        assert_eq!(game.status, GameStatus::Finished);
        assert_eq!(game.turn(), before + 1, "going out is a turn taken");
    }

    /// GAME-2: a seat leaving, by resigning, being force-resigned or timing
    /// out, finishes the game as `Played` when one seat is left `Playing` and
    /// lets it go on while two are. (Going out is `going_out_carries_one_adjustment_…`'s,
    /// and the scoreless limit's `Played` finish is
    /// `the_sixth_scoreless_turn_ends_the_game_and_is_a_turn_taken`'s.)
    #[test]
    fn a_departure_finishes_the_game_as_played_only_when_one_seat_is_left_playing() {
        type Leave = (&'static str, fn(&mut GameSession, u8) -> Applied);
        let leave: [Leave; 3] = [
            ("a resignation", |game, seat| {
                game.apply(
                    GameCommand::sent_by(
                        PlayerId(["alice", "bob", "carol", "dave"][seat as usize].into()),
                        GameMessage::Resign { seat },
                    ),
                    NOW,
                )
                .unwrap()
            }),
            ("a force-resign", |game, seat| {
                send_as_creator(game, GameMessage::ForceResign { seat })
            }),
            ("a timeout", |game, seat| {
                // The seat on turn is the one that times out: make it the one.
                game.current_seat = seat;
                game.turn_started_at = NOW - 3601;
                game.apply(GameCommand::System(SystemMessage::TimeOut { seat }), NOW)
                    .unwrap()
            }),
        ];
        fn send_as_creator(game: &mut GameSession, message: GameMessage) -> Applied {
            game.apply(GameCommand::sent_by(PlayerId("alice".into()), message), NOW)
                .unwrap()
        }
        let four = || {
            let mut game = GameSession::new(
                "four".to_string(),
                ["alice", "bob", "carol", "dave"]
                    .iter()
                    .enumerate()
                    .map(|(number, player)| seat(number as u8, player))
                    .collect(),
                Some("alice".to_string()),
                7,
                VariantRules::official(),
                3600,
            );
            send(&mut game, GameMessage::Start).unwrap();
            game
        };
        for (name, leaves) in leave {
            // Two of two: one seat is left, and the game is played out.
            let mut game = started(2);
            let applied = leaves(&mut game, 1);
            assert_eq!(applied.finished, Some(Finish::Played), "{name}, of two");
            assert_eq!(game.status, GameStatus::Finished, "{name}, of two");
            assert_eq!(game.winner_seat, Some(0), "{name}, of two");

            // One of three leaves two: the game goes on.
            let mut game = started(3);
            let applied = leaves(&mut game, 2);
            assert_eq!(applied.finished, None, "{name}, of three");
            assert_eq!(game.status, GameStatus::Active, "{name}, of three");
            // And the next of them leaves one: it finishes as played.
            let applied = leaves(&mut game, 1);
            assert_eq!(applied.finished, Some(Finish::Played), "{name}, then");
            assert_eq!(game.status, GameStatus::Finished, "{name}, then");

            // Two of four leave two: still going.
            let mut game = four();
            leaves(&mut game, 3);
            let applied = leaves(&mut game, 2);
            assert_eq!(applied.finished, None, "{name}, two of four");
            assert_eq!(game.status, GameStatus::Active, "{name}, two of four");
        }

        // Going out, with the bag empty, finishes it as played.
        let mut game = started(2);
        let out = rack_of(&['A', 'T']);
        game.seats[0].set_rack(out);
        game.bag.clear();
        let candidate = opening(&game, &out);
        let applied = send(&mut game, GameMessage::Place { seat: 0, candidate }).unwrap();
        assert_eq!(applied.finished, Some(Finish::Played), "going out");
        assert_eq!(game.status, GameStatus::Finished);
    }

    /// GAME-7 and TIME-3: a seat exceeding its time limit is retired, a seat
    /// within it and one at exactly the limit are not (*exceeds*), and a
    /// timeout, a resignation and a force-resign each return the seat's tiles
    /// to the bag.
    #[test]
    fn a_seat_is_timed_out_only_when_it_exceeds_the_limit_and_every_departure_returns_its_tiles() {
        let time_out = |game: &mut GameSession| {
            game.apply(GameCommand::System(SystemMessage::TimeOut { seat: 0 }), NOW)
        };
        for (elapsed, times_out) in [(3599, false), (3600, false), (3601, true)] {
            let mut game = started(3);
            game.turn_started_at = NOW - elapsed;
            let before = picture(&game);
            match (time_out(&mut game), times_out) {
                (Ok(_), true) => assert!(
                    matches!(
                        game.seats()[0].state,
                        SeatState::Departed {
                            how: game_wire::Departure::TimedOut,
                            ..
                        }
                    ),
                    "{elapsed}: recorded as a timeout, got {:?}",
                    game.seats()[0].state
                ),
                (Err(error), false) => {
                    assert_eq!(error, ApplyError::NotOverdue, "{elapsed} s of 3600");
                    assert_eq!(picture(&game), before, "{elapsed} s of 3600");
                }
                (result, _) => panic!("{elapsed} s of 3600: {result:?}"),
            }
        }

        // Each way out returns the whole rack, and the seat then holds none.
        use game_wire::Departure;
        let departures: [(&str, GameCommand, u8, Departure); 3] = [
            (
                "a resignation",
                by("carol", GameMessage::Resign { seat: 2 }),
                2,
                Departure::Resigned,
            ),
            (
                "a force-resign",
                by("alice", GameMessage::ForceResign { seat: 2 }),
                2,
                Departure::ForceResigned,
            ),
            (
                "a timeout",
                GameCommand::System(SystemMessage::TimeOut { seat: 0 }),
                0,
                Departure::TimedOut,
            ),
        ];
        for (name, command, seat, departure) in departures {
            let mut game = started(3);
            game.turn_started_at = NOW - 3601;
            // A blank among the departing rack goes back to the bag as a blank.
            let mut rack = rack_of(&['A', 'T']);
            rack.blanks = 1;
            game.seats[seat as usize].set_rack(rack);
            let held = rack.count() as usize;
            assert!(held > 0, "{name}: the seat was dealt tiles");
            let (bag, blanks) = (game.bag().len(), blanks_in(game.bag()));
            game.apply(command, NOW).unwrap();
            assert_eq!(game.seats()[seat as usize].rack().count(), 0, "{name}");
            assert_eq!(game.bag().len(), bag + held, "{name}");
            assert!(
                blanks_in(game.bag()) > blanks,
                "{name}: the blank goes back to the bag"
            );
            assert!(
                matches!(
                    game.seats()[seat as usize].state,
                    SeatState::Departed { how, .. } if how == departure
                ),
                "{name}: recorded as {departure:?}, got {:?}",
                game.seats()[seat as usize].state
            );
        }
    }

    fn blanks_in(bag: &[Tile]) -> usize {
        bag.iter()
            .filter(|tile| matches!(tile, Tile::Blank { .. }))
            .count()
    }

    /// GAME-1: calling a game off freezes the `Invited` and `Claimed` seats as
    /// they stand, and an abort from `Active` the `Playing` and `Departed`
    /// ones; afterwards every play and seat message is refused and a chat is
    /// still accepted; an abort of a `Finished` or an `Aborted` game is refused.
    #[test]
    fn an_abort_freezes_the_seats_and_afterwards_only_a_chat_is_accepted() {
        let rack = rack_of(&['A', 'T']);
        let every_play_and_seat_message = || -> Vec<(&'static str, GameCommand)> {
            let mut scratch = started(2);
            scratch.seats[0].set_rack(rack);
            let candidate = opening(&scratch, &rack);
            vec![
                (
                    "Place",
                    by("alice", GameMessage::Place { seat: 0, candidate }),
                ),
                ("Pass", by("alice", GameMessage::Pass { seat: 0 })),
                (
                    "Exchange",
                    by(
                        "alice",
                        GameMessage::Exchange {
                            seat: 0,
                            tiles: vec![Tile::Letter(Letter::from('A'))],
                        },
                    ),
                ),
                ("Resign", by("bob", GameMessage::Resign { seat: 1 })),
                (
                    "ForceResign",
                    by("alice", GameMessage::ForceResign { seat: 1 }),
                ),
                ("Start", by("alice", GameMessage::Start)),
                ("KeepRequested", by("alice", GameMessage::KeepRequested)),
                (
                    "SeatAdded",
                    by(
                        "alice",
                        GameMessage::SeatAdded {
                            seat: game_wire::NewSeat::Open,
                        },
                    )
                    .resolving(lookup_of("Open seat", None)),
                ),
                (
                    "InvitationAccepted",
                    by("carol", GameMessage::InvitationAccepted { seat: SeatId(2) }),
                ),
                (
                    "InvitationDeclined",
                    by("carol", GameMessage::InvitationDeclined { seat: SeatId(2) }),
                ),
                (
                    "SeatWithdrawn",
                    by("alice", GameMessage::SeatWithdrawn { seat: SeatId(2) }),
                ),
                (
                    "SeatsSwapped",
                    by(
                        "alice",
                        GameMessage::SeatsSwapped {
                            a: SeatId(0),
                            b: SeatId(1),
                        },
                    ),
                ),
                ("System LinkAccepted", accepted_by_link(SeatId(2), "dave")),
                (
                    "System LinkDeclined",
                    GameCommand::System(SystemMessage::LinkDeclined { seat: SeatId(2) }),
                ),
            ]
        };

        let from_waiting = {
            // Alice and Bob claimed, Carol invited and not yet answered; calling
            // it off cancels her invitation (GAME-1), so she may not chat.
            let mut game = waiting_with_a_third("name");
            let mut frozen: Vec<_> = game.seats().to_vec();
            send_as(&mut game, "alice", GameMessage::CallOff);
            // Calling it off takes it off her own list, her seat's too.
            frozen[0].hidden_by_player = true;
            (game, frozen, vec!["alice", "bob"])
        };
        let from_active = {
            // Alice and Bob playing, Carol departed.
            let mut game = started(3);
            send_as(&mut game, "carol", GameMessage::Resign { seat: 2 });
            let frozen: Vec<_> = game.seats().to_vec();
            send_as(&mut game, "alice", GameMessage::Abort);
            (game, frozen, vec!["alice", "bob", "carol"])
        };
        for (from, (mut game, frozen, people)) in
            [("Waiting", from_waiting), ("Active", from_active)]
        {
            assert_eq!(game.status, GameStatus::Aborted, "{from}");
            assert_eq!(game.seats(), &frozen[..], "{from}: the seats as they stood");
            for (what, command) in every_play_and_seat_message() {
                let before = picture(&game);
                assert!(
                    game.apply(command, NOW).is_err(),
                    "{what} on a game aborted from {from}"
                );
                assert_eq!(picture(&game), before, "{what} from {from}");
            }
            for who in people {
                game.apply(
                    by(
                        who,
                        GameMessage::ChatPosted {
                            body: "oh well".into(),
                        },
                    ),
                    NOW,
                )
                .unwrap_or_else(|error| {
                    panic!("{who} chats after an abort from {from}: {error:?}")
                });
            }
            if from == "Waiting" {
                assert_eq!(
                    game.apply(
                        by(
                            "carol",
                            GameMessage::ChatPosted {
                                body: "oh well".into()
                            }
                        ),
                        NOW
                    )
                    .unwrap_err(),
                    ApplyError::NotSeated,
                    "an invitation cancelled by the abort is not an unanswered one"
                );
            }
            assert_eq!(game.seats(), &frozen[..], "{from}: a chat moves no seat");
            let before = picture(&game);
            assert_eq!(
                game.apply(by("alice", GameMessage::Abort), NOW)
                    .unwrap_err(),
                ApplyError::GameOver,
                "{from}: an abort of an aborted game"
            );
            assert_eq!(picture(&game), before);
        }
        let mut over = finished();
        let before = picture(&over);
        assert_eq!(
            over.apply(by("alice", GameMessage::Abort), NOW)
                .unwrap_err(),
            ApplyError::GameOver
        );
        assert_eq!(picture(&over), before);
    }

    fn send_as(game: &mut GameSession, who: &str, message: GameMessage) {
        game.apply(by(who, message), NOW).unwrap();
    }

    // ---- the reasons a refusal keeps ---------------------------------------

    #[test]
    fn every_refusal_keeps_the_reason_the_routes_have_always_answered() {
        let cases = [
            (ApplyError::NotYourTurn { seat: 1 }, Reason::NotYourTurn),
            (
                ApplyError::SeatNotPlaying { seat: 1 },
                Reason::SeatAlreadyResigned,
            ),
            (ApplyError::UnknownSeat { seat: 9 }, Reason::UnknownSeat),
            (ApplyError::GameNotActive, Reason::GameNotActive),
            (ApplyError::GameNotActiveToResign, Reason::GameNotActive),
            (
                ApplyError::GameNotActiveToForceResign,
                Reason::GameNotActive,
            ),
            (ApplyError::GameNotActiveToAbort, Reason::GameNotActive),
            (
                ApplyError::UnknownEdition {
                    variant: "klingon".into(),
                },
                Reason::UnknownVariant,
            ),
            (
                ApplyError::MoveTimeLimitOutOfRange { requested: 10 },
                Reason::MoveTimeLimitOutOfRange,
            ),
            (
                ApplyError::AfterStart(BeforeStart::Terms),
                Reason::GameNotWaiting,
            ),
            (
                ApplyError::AfterStart(BeforeStart::CallOff),
                Reason::GameNotWaiting,
            ),
            (ApplyError::GameOver, Reason::GameAlreadyEnded),
            (
                ApplyError::CreatorSeatProtected,
                Reason::CreatorSeatProtected,
            ),
            (ApplyError::NotSeated, Reason::NotSeated),
            (ApplyError::ChatEmpty, Reason::ChatEmpty),
            (
                ApplyError::ChatTooLong { length: 1001 },
                Reason::ChatTooLong,
            ),
            (
                ApplyError::IllegalMove(MoveError::InvalidMove),
                Reason::MoveRefused,
            ),
            (ApplyError::RackMismatch, Reason::MoveRefused),
            (ApplyError::BagTooSmall, Reason::MoveRefused),
            (ApplyError::TilesNotInRack, Reason::MoveRefused),
            (
                ApplyError::AfterStart(BeforeStart::Add),
                Reason::GameNotWaiting,
            ),
            (
                ApplyError::AfterStart(BeforeStart::Withdraw),
                Reason::GameNotWaiting,
            ),
            (
                ApplyError::AfterStart(BeforeStart::Reorder),
                Reason::GameNotWaiting,
            ),
            (ApplyError::SeatsNotFilled, Reason::SeatsNotFilled),
            (ApplyError::TooFewSeats, Reason::TooFewSeats),
            (ApplyError::SeatSpent, Reason::InvitationNotAvailable),
            (ApplyError::UnknownSeatId(SeatId(9)), Reason::UnknownSeat),
            (ApplyError::GameNotOver, Reason::GameNotOver),
            (ApplyError::GameAborted, Reason::GameAborted),
            (ApplyError::NotYourInvitation, Reason::NotYourInvitation),
            (
                ApplyError::InvitationNotAvailable,
                Reason::InvitationNotAvailable,
            ),
            (
                ApplyError::AfterStart(BeforeStart::Invitation),
                Reason::GameNotWaiting,
            ),
            (ApplyError::Unknown("x".into()), Reason::Internal),
            // The two a route never answers, because the scheduler sends them
            // on a turn it has checked: a defect, the one 500.
            (ApplyError::NotOverdue, Reason::Internal),
            (
                ApplyError::ReminderAlreadySent { seat: 0 },
                Reason::Internal,
            ),
        ];
        // Every variant is a row: one added without a row does not compile.
        fn is_a_row(error: &ApplyError) -> &'static str {
            match error {
                ApplyError::NotYourTurn { .. } => "NotYourTurn",
                ApplyError::SeatNotPlaying { .. } => "SeatNotPlaying",
                ApplyError::UnknownSeat { .. } => "UnknownSeat",
                ApplyError::GameNotActive => "GameNotActive",
                ApplyError::GameNotActiveToResign => "GameNotActiveToResign",
                ApplyError::GameNotActiveToForceResign => "GameNotActiveToForceResign",
                ApplyError::GameOver => "GameOver",
                ApplyError::GameAborted => "GameAborted",
                ApplyError::NotYourInvitation => "NotYourInvitation",
                ApplyError::InvitationNotAvailable => "InvitationNotAvailable",
                ApplyError::AfterStart(_) => "AfterStart",
                ApplyError::GameNotActiveToAbort => "GameNotActiveToAbort",
                ApplyError::UnknownEdition { .. } => "UnknownEdition",
                ApplyError::MoveTimeLimitOutOfRange { .. } => "MoveTimeLimitOutOfRange",
                ApplyError::SeatsNotFilled => "SeatsNotFilled",
                ApplyError::TooFewSeats => "TooFewSeats",
                ApplyError::SeatSpent => "SeatSpent",
                ApplyError::UnknownSeatId(_) => "UnknownSeatId",
                ApplyError::GameNotOver => "GameNotOver",
                ApplyError::CreatorSeatProtected => "CreatorSeatProtected",
                ApplyError::NotSeated => "NotSeated",
                ApplyError::ChatEmpty => "ChatEmpty",
                ApplyError::ChatTooLong { .. } => "ChatTooLong",
                ApplyError::IllegalMove(_) => "IllegalMove",
                ApplyError::RackMismatch => "RackMismatch",
                ApplyError::BagTooSmall => "BagTooSmall",
                ApplyError::TilesNotInRack => "TilesNotInRack",
                ApplyError::NotOverdue => "NotOverdue",
                ApplyError::ReminderAlreadySent { .. } => "ReminderAlreadySent",
                ApplyError::Unknown(_) => "Unknown",
            }
        }
        let rows: std::collections::BTreeSet<_> =
            cases.iter().map(|(error, _)| is_a_row(error)).collect();
        assert_eq!(rows.len(), 30, "every variant has a row: {rows:?}");
        for (error, reason) in cases {
            assert_eq!(Refusal::from(error.clone()).reason, reason, "{error:?}");
        }
        let too_long = Refusal::from(ApplyError::ChatTooLong { length: 1001 });
        let violation = too_long.violation.expect("the limit is stated");
        assert_eq!((violation.value, violation.limit), (1001, 1000));
    }
}
