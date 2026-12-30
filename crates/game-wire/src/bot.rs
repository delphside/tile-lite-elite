//! One bot in one seat, the same code in the server and in a client.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use engine_core::{EngineAction, EnginePlayer, EngineRequest, GameEngine, Level, LevelError};
use rules_shared::{GameState, Rack, VariantRules, dictionary_by_name};
use tokio::sync::Semaphore;

use crate::{
    GameId, GameLink, GameMessage, GameStatus, GameUpdate, GameView, SeatRack, SeatRef, SeatState,
    SubmitError,
};

/// What bounds a bot's searches (71-06, *How the engine uses the blocking
/// pool*): the permits every search in the process shares, and how long one
/// search may take once it holds its permit.
#[derive(Clone, Debug)]
pub struct SearchLimit {
    /// The server's `engine_limit`: one permit per search running.
    pub permits: Arc<Semaphore>,
    /// The server's `ENGINE_TURN_TIMEOUT`, also given to the engine as its
    /// budget.
    pub turn_timeout: Duration,
}

/// Why a view gives a seat no turn to decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoTurn {
    /// The game is not in play, or another seat is on turn.
    NotOnTurn,
    /// The view does not show this seat's rack: it is not this viewer's.
    RackHidden,
    /// The game's dictionary is not one this build has, so no engine here
    /// can play it. A bot logs it; the move time limit retires the seat.
    UnknownDictionary(String),
}

/// One turn to decide, owned, so it can move to a blocking thread.
pub struct Turn {
    seat: u8,
    state: GameState,
    rack: Rack,
    rules: VariantRules,
}

impl Turn {
    /// The turn the view puts this seat on, or why there is none.
    pub fn from_view(view: &GameView, seat: u8) -> Result<Turn, NoTurn> {
        if view.status != GameStatus::Active || view.current_seat != seat {
            return Err(NoTurn::NotOnTurn);
        }
        let rack = view
            .seats
            .iter()
            .find(|s| s.number == seat)
            .and_then(|s| match &s.state {
                SeatState::Playing {
                    rack: SeatRack::Visible(rack),
                    ..
                } => Some(*rack),
                _ => None,
            })
            .ok_or(NoTurn::RackHidden)?;
        let rules = view.variant.rules();
        let dictionary = dictionary_by_name(&view.language)
            .ok_or_else(|| NoTurn::UnknownDictionary(view.language.clone()))?;
        let state = GameState::from_board(view.board, &rules, dictionary);
        Ok(Turn {
            seat,
            state,
            rack,
            rules,
        })
    }

    /// Asks the engine player what to do. It searches until done, out of
    /// `budget`, or `stop` is set.
    pub fn decide(
        &self,
        player: &mut dyn EnginePlayer,
        budget: Option<Duration>,
        stop: &AtomicBool,
    ) -> GameMessage {
        let seat = self.seat;
        let response = player.choose_action(EngineRequest {
            state: &self.state,
            seat_number: seat,
            rack: &self.rack,
            rules: &self.rules,
            time_budget_ms: budget.map(|b| u64::try_from(b.as_millis()).unwrap_or(u64::MAX)),
            stop,
        });
        match response.action {
            EngineAction::Place(candidate) => GameMessage::Place { seat, candidate },
            EngineAction::Pass => GameMessage::Pass { seat },
            EngineAction::Exchange(tiles) => GameMessage::Exchange { seat, tiles },
            EngineAction::Resign => GameMessage::Resign { seat },
        }
    }
}

/// Given a view of a game and the seat's engine player, decide whether it is
/// this seat's turn and what to do about it (71-06b, *What changes: who calls
/// it*), on the calling thread. `None` where [`Turn::from_view`] finds no
/// turn. A bot
/// runs the same decision on the blocking pool instead; see [`Bot::run`].
pub fn take_turn(
    player: &mut dyn EnginePlayer,
    view: &GameView,
    seat: u8,
    budget: Option<Duration>,
    stop: &AtomicBool,
) -> Option<GameMessage> {
    Turn::from_view(view, seat)
        .ok()
        .map(|turn| turn.decide(player, budget, stop))
}

/// One bot in one seat. Generic over the link, so the same code is the
/// server's `Bot<InProcessLink>` and a harness's bot over an external link,
/// each compiled for its link: no `dyn GameLink` anywhere. It never signs
/// in; its link did.
pub struct Bot<L: GameLink> {
    link: L,
    seat: SeatRef,
    /// Shared with the blocking thread searching for it. A search that
    /// overran keeps it until it returns, so the next search waits for it.
    player: Arc<Mutex<Box<dyn EnginePlayer>>>,
    limit: SearchLimit,
}

impl<L: GameLink> Bot<L> {
    /// Starts the engine at `level`, or at its default when `None`, so a
    /// level the engine refuses is caught before the bot plays.
    pub fn new(
        link: L,
        seat: SeatRef,
        engine: &dyn GameEngine,
        level: Option<Level>,
        limit: SearchLimit,
    ) -> Result<Self, LevelError> {
        let player = engine.start(level.unwrap_or(engine.default_level()))?;
        Ok(Self {
            link,
            seat,
            player: Arc::new(Mutex::new(player)),
            limit,
        })
    }

    /// The object's loop. Its link is scoped to its own seat's game. It ends
    /// with the game, when the game is removed or the link closes, or when
    /// the permits are closed.
    pub async fn run(self) {
        let mut link = self.link;
        // A search that ran out of time and has not yet returned. While it
        // holds its permit and the player, the bot starts no other: one
        // broken engine keeps one permit, never more (71-06).
        let mut overrun: Option<Overrun> = None;
        // Its game's dictionary is missing once, so it is logged once.
        let mut told_no_dictionary = false;
        while let Ok(update) = link.on_event().await {
            match update {
                GameUpdate::Game { view, .. } => {
                    if view.status.is_over() {
                        return;
                    }
                    let Some(number) = view.number_of(self.seat.seat) else {
                        continue;
                    };
                    let turn = match Turn::from_view(&view, number) {
                        Ok(turn) => turn,
                        Err(NoTurn::UnknownDictionary(language)) => {
                            if told_no_dictionary {
                                continue;
                            }
                            told_no_dictionary = true;
                            tracing::warn!(
                                game_id = %self.seat.game_id.0,
                                seat_id = self.seat.seat.0,
                                language,
                                "no dictionary in this build for the game; the seat stays on turn"
                            );
                            continue;
                        }
                        Err(_) => continue,
                    };
                    if let Some(running) = &mut overrun {
                        if running.still_running() {
                            continue;
                        }
                        overrun = None;
                    }
                    let Ok(permit) = self.limit.permits.clone().acquire_owned().await else {
                        return;
                    };
                    // A failure was logged, and the seat stays on turn.
                    match search(
                        &self.player,
                        turn,
                        &self.seat,
                        self.limit.turn_timeout,
                        permit,
                    )
                    .await
                    {
                        Searched::Chose(message) => {
                            send(&link, view.game_id.clone(), message).await;
                        }
                        Searched::Failed => {}
                        Searched::Overran(running) => {
                            running.watch(&self.seat, self.limit.turn_timeout);
                            overrun = Some(running);
                        }
                    }
                }
                GameUpdate::GameRemoved(_) => return,
                GameUpdate::Seats(_) => {} // never on an object's link
            }
        }
    }
}

/// What one search came to.
enum Searched {
    Chose(GameMessage),
    /// The engine panicked; logged.
    Failed,
    /// Its time ran out and the engine was asked to stop; logged. Its
    /// thread may still be running.
    Overran(Overrun),
}

/// A search whose time ran out, until its thread returns.
struct Overrun {
    /// Set by the search's thread as it ends, however it ends.
    returned: Arc<AtomicBool>,
}

impl Overrun {
    /// Whether the overrun search still holds its permit.
    fn still_running(&self) -> bool {
        !self.returned.load(Ordering::Acquire)
    }

    /// Logs an alert if the search still holds its permit a whole further
    /// turn's time past its own (71-06: a permit held well past its time).
    /// Timed on its own clock, so it fires whether or not another view comes.
    fn watch(&self, seat: &SeatRef, timeout: Duration) {
        let returned = self.returned.clone();
        let seat = seat.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            if !returned.load(Ordering::Acquire) {
                tracing::error!(
                    game_id = %seat.game_id.0,
                    seat_id = seat.seat.0,
                    overrun_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    "engine still holds its search permit well past its time; this bot searches no more until it returns"
                );
            }
        });
    }
}

/// Sets its flag when dropped, so a search's end is seen even after a panic.
struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Runs one search on the blocking pool under `timeout`, the permit moved in
/// so it is held until the engine returns (71-06). A panic or a search past
/// its time is logged, leaving the seat on turn for the move time limit to
/// retire.
async fn search(
    player: &Arc<Mutex<Box<dyn EnginePlayer>>>,
    turn: Turn,
    seat: &SeatRef,
    timeout: Duration,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Searched {
    let stop = Arc::new(AtomicBool::new(false));
    let returned = Arc::new(AtomicBool::new(false));
    let task = tokio::task::spawn_blocking({
        let player = player.clone();
        let stop = stop.clone();
        let returned = SetOnDrop(returned.clone());
        let seat = seat.clone();
        move || {
            // Dropped last: the permit goes back, then the end is marked.
            let _returned = returned;
            let _permit = permit;
            let started = Instant::now();
            // A panic in an earlier search poisons the lock; the player is
            // still the one to ask, so take it back.
            let mut player = player
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let message = turn.decide(&mut **player, Some(timeout), &stop);
            if stop.load(Ordering::Relaxed) {
                tracing::warn!(
                    game_id = %seat.game_id.0,
                    seat_id = seat.seat.0,
                    held_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    budget_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    "engine returned its search permit after its time ran out"
                );
            }
            message
        }
    });
    match tokio::time::timeout(timeout, task).await {
        Ok(Ok(message)) => Searched::Chose(message),
        Ok(Err(join_error)) => {
            tracing::error!(
                game_id = %seat.game_id.0,
                seat_id = seat.seat.0,
                %join_error,
                "engine panicked while choosing a move; the seat stays on turn"
            );
            Searched::Failed
        }
        Err(_elapsed) => {
            stop.store(true, Ordering::Relaxed);
            tracing::warn!(
                game_id = %seat.game_id.0,
                seat_id = seat.seat.0,
                budget_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                "engine exceeded its move budget; the seat stays on turn"
            );
            Searched::Overran(Overrun { returned })
        }
    }
}

/// Submits, and on a failed save sends the same message once more after
/// `Retry-After`; then it waits, and the move time limit takes over (G6).
/// Any other answer is final: the next state says what to do.
async fn send<L: GameLink>(link: &L, game_id: GameId, message: GameMessage) {
    if let Err(SubmitError::NotSaved { retry_after }) =
        link.submit(game_id.clone(), message.clone()).await
    {
        tokio::time::sleep(retry_after).await;
        let _ = link.submit(game_id, message).await;
    }
}
