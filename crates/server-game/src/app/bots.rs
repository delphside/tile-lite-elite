//! **The server's own bots** (71-06, *The model*): every engine seat is played
//! by a [`game_wire::Bot`] over an [`InProcessLink`], a client of the Game
//! service like a person's browser. No bot runs inside a request: a route
//! answers when its own change is saved, and the bot hears of the change from
//! its game's channel, decides under `engine_limit` and submits its move
//! through [`game_service::submit_with`], where it is applied, saved and
//! published like any other.
//!
//! **Who a bot is.** An engine seat is held by the account of a bot the server
//! runs ([`BotList`], `TILE_LITE_ELITE_BOTS`): a row of `players` with no
//! address and no password. The link views the game as that account, so the bot
//! is shown exactly what a person holding the seat is, its own rack included,
//! and it sends its commands as that account. The link checks, before the
//! command reaches `apply`, that the seat a message names is the bot's own, as
//! a route checks a person's.
//!
//! **Configuration.** The engine and its level come from the bot list, found by
//! the seat's account. The bound on searches is `engine_limit`
//! (`TILE_LITE_ELITE_ENGINE_CONCURRENCY`) and the time each gets is
//! [`ENGINE_TURN_TIMEOUT`], both in 4.4.1.
//!
//! **One bot for each seat.** [`ensure_bot`] starts one where none is running
//! for the seat. The Game service calls it after every change that leaves a
//! game under way, [`resume`] calls it for the games loaded at start-up, and a
//! bot ends when its game is over or deleted, which frees the seat's place.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Instant;

use game_wire::{
    Accepted, Bot, GameId, GameLink, GameUpdate, LinkError, SearchLimit, SeatId, SeatRef,
    SubmitError,
};

use super::events::{GameUpdates, updates_for};
use super::game_service::{self, Submission};
use super::*;
use crate::game_state::Viewer;

/// How long an engine gets to choose an action once it holds a search permit.
/// Hobby-project default; not yet configurable per engine or per game. Listed
/// in 4.4.1.
pub(crate) const ENGINE_TURN_TIMEOUT: Duration = Duration::from_secs(5);

/// The seats that have a bot running, by game and seat id.
#[derive(Default)]
pub(crate) struct RunningBots {
    seats: Mutex<HashSet<(String, SeatId)>>,
    /// How many bot tasks have ever been spawned, for the test that the guard
    /// in [`ensure_bot`] stops a second: the set's size cannot show it, as it
    /// stays one however many tasks share a key.
    #[cfg(test)]
    spawned: std::sync::atomic::AtomicUsize,
}

impl RunningBots {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashSet<(String, SeatId)>> {
        // One statement changes the set at a time, so a panic elsewhere leaves
        // it whole.
        self.seats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a bot is running for the seat.
    #[cfg(test)]
    pub(crate) fn is_running(&self, game_id: &str, seat: SeatId) -> bool {
        self.lock().contains(&(game_id.to_string(), seat))
    }

    /// How many bot tasks have been spawned in all, finished ones included.
    #[cfg(test)]
    pub(crate) fn spawned(&self) -> usize {
        self.spawned.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many bots are running.
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.lock().len()
    }
}

/// A seat's place in [`RunningBots`], held by its bot's task: dropped when the
/// task ends, however it ends.
struct Place {
    bots: Arc<RunningBots>,
    key: (String, SeatId),
}

impl Drop for Place {
    fn drop(&mut self) {
        self.bots.lock().remove(&self.key);
    }
}

/// The engine seats of a game under way: the seats that need a bot.
pub(crate) fn engine_seats_to_run(game: &GameSession) -> Vec<SeatId> {
    if game.status != api::GameStatus::Active {
        return Vec::new();
    }
    game.seats()
        .iter()
        .filter(|seat| seat.kind == api::SeatKind::Engine && seat.is_playing())
        .map(|seat| seat.id)
        .collect()
}

/// Starts the bot of an engine seat, unless one is running for it.
pub(crate) fn ensure_bot(state: &AppState, game_id: &str, seat: SeatId) {
    let key = (game_id.to_string(), seat);
    if !state.bots.lock().insert(key.clone()) {
        return;
    }
    let place = Place {
        bots: state.bots.clone(),
        key,
    };
    #[cfg(test)]
    state
        .bots
        .spawned
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let state = state.clone();
    let game_id = game_id.to_string();
    tokio::spawn(async move {
        let _place = place;
        play(&state, &game_id, seat).await;
    });
}

/// Starts a bot for each engine seat of each game under way: the binary calls
/// it after the games are loaded and before it starts the scheduler and binds
/// its port, so a game already on an engine's turn is played from the first
/// moment, the bot waiting on its game's channel for anything it must answer.
pub async fn resume(state: &AppState) {
    for handle in state.game_handles().await {
        let Some(game) = read_saved_or_skip(state, handle).await else {
            continue;
        };
        let game_id = game.id.clone();
        for seat in engine_seats_to_run(&game) {
            ensure_bot(state, &game_id, seat);
        }
    }
}

impl AppState {
    /// [`resume`], for the binary.
    pub async fn resume_bots(&self) {
        resume(self).await;
    }
}

/// One bot's whole life: its engine, its link and its loop.
async fn play(state: &AppState, game_id: &str, seat: SeatId) {
    let (engine, level) = {
        let game = match state.read_saved_game(game_id).await {
            Ok(Some(game)) => game,
            // Deleted, or unreadable: nothing to play, and the next change
            // that moves the game starts the bot again.
            Ok(None) | Err(_) => return,
        };
        let Some(held) = game.seats().iter().find(|held| held.id == seat) else {
            return;
        };
        let listed = held
            .player
            .as_ref()
            .and_then(|account| state.bot_list.by_account(&account.0));
        let engine = listed.and_then(|bot| state.engines.find(&bot.engine_id));
        match (listed, engine) {
            (Some(listed), Some(engine))
                if engine
                    .metadata()
                    .supported_variants
                    .iter()
                    .any(|variant| variant == &game.variant) =>
            {
                (engine, listed.level)
            }
            _ => {
                // The seat stays on turn, as a silent person's would, and the
                // move time limit retires it.
                tracing::error!(
                    game_id,
                    seat_id = seat.0,
                    "no bot this server runs plays this seat's game; the seat stays on turn"
                );
                return;
            }
        }
    };
    let link = match InProcessLink::open(state, game_id, seat).await {
        Ok(link) => link,
        Err(problem) => {
            tracing::warn!(
                game_id,
                seat_id = seat.0,
                reason = ?problem.reason(),
                "a bot could not subscribe to its game"
            );
            return;
        }
    };
    let limit = SearchLimit {
        permits: state.engine_limit.clone(),
        turn_timeout: state.engine_turn_timeout,
    };
    let seat_ref = SeatRef {
        game_id: GameId(game_id.to_string()),
        seat,
    };
    match Bot::new(link, seat_ref, &*engine, Some(level), limit) {
        Ok(bot) => bot.run().await,
        Err(error) => tracing::error!(
            game_id,
            seat_id = seat.0,
            %error,
            "an engine refused its level; the seat stays on turn"
        ),
    }
}

/// The glue between a bot and the server (71-02, *The in-process link*): the
/// game's updates for the bot's seat, and its messages through the Game
/// service.
pub(crate) struct InProcessLink {
    state: AppState,
    game_id: String,
    seat: SeatId,
    /// The bot's account, which holds the seat: who the link sends as.
    account: PlayerId,
    updates: GameUpdates,
    /// When the last view of the game was handed over: a move's time is how
    /// long the bot took to answer it.
    viewed_at: Mutex<Option<Instant>>,
}

impl InProcessLink {
    /// A link scoped to one engine seat's game, which starts with the game as
    /// it now is. The seat's account is its bot's.
    pub(crate) async fn open(
        state: &AppState,
        game_id: &str,
        seat: SeatId,
    ) -> Result<Self, ApiProblem> {
        let account = {
            let game = state
                .read_saved_game(game_id)
                .await?
                .ok_or_else(|| ApiProblem::new(Reason::GameNotFound, "Game not found"))?;
            game.seats()
                .iter()
                .find(|held| held.id == seat && held.kind == api::SeatKind::Engine)
                .and_then(|held| held.player.clone())
                .ok_or_else(|| {
                    ApiProblem::new(Reason::NotInGame, "You are not part of this game")
                })?
        };
        let updates = updates_for(state, game_id, Viewer::Account(account.clone())).await?;
        Ok(Self {
            state: state.clone(),
            game_id: game_id.to_string(),
            seat,
            account,
            updates,
            viewed_at: Mutex::new(None),
        })
    }

    fn microseconds_since_view(&self) -> Option<u64> {
        let viewed = (*self
            .viewed_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))?;
        Some(u64::try_from(viewed.elapsed().as_micros()).unwrap_or(u64::MAX))
    }
}

impl GameLink for InProcessLink {
    async fn on_event(&mut self) -> Result<GameUpdate, LinkError> {
        let update = self.updates.next().await.ok_or(LinkError::Closed)?;
        if matches!(update, GameUpdate::Game { .. }) {
            *self
                .viewed_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        }
        Ok(update)
    }

    async fn submit(&self, game_id: GameId, message: GameMessage) -> Result<Accepted, SubmitError> {
        let refuse = |problem: ApiProblem| SubmitError::Refused(Box::new(problem.error_dto()));
        if game_id.0 != self.game_id {
            return Err(refuse(ApiProblem::new(
                Reason::GameNotFound,
                "Game not found",
            )));
        }
        let seat = self.seat;
        let elapsed_us = self.microseconds_since_view();
        let sent = game_service::submit_with(&self.state, &self.game_id, |game| {
            require_own_engine_seat(game, seat, &self.account, &message)?;
            let submission =
                Submission::new(GameCommand::sent_by(self.account.clone(), message.clone()))
                    .with_snapshot();
            Ok(match elapsed_us {
                Some(elapsed_us) => submission.measured(elapsed_us),
                None => submission,
            })
        })
        .await;
        let accepted = match sent {
            Ok(accepted) => accepted,
            Err(error) => {
                let problem = ApiProblem::from(error);
                return Err(match (problem.reason(), problem.retry_after_seconds()) {
                    (Reason::ServiceBusy, Some(seconds)) => SubmitError::NotSaved {
                        retry_after: Duration::from_secs(u64::from(seconds)),
                    },
                    _ => refuse(problem),
                });
            }
        };
        accepted
            .told_to(&self.state, &Viewer::Account(self.account.clone()))
            .await
            .map_err(refuse)
    }
}

/// The rule a route applies for a person, applied for a bot: it may play, pass,
/// exchange or resign, and only for its own seat.
fn require_own_engine_seat(
    game: &GameSession,
    seat: SeatId,
    account: &PlayerId,
    message: &GameMessage,
) -> Result<(), ApiProblem> {
    let named = match message {
        GameMessage::Place { seat, .. }
        | GameMessage::Pass { seat }
        | GameMessage::Exchange { seat, .. }
        | GameMessage::Resign { seat } => *seat,
        _ => {
            // A bot sends no other message; it is told what a message for a
            // seat that is not its own is told.
            return Err(ApiProblem::new(
                Reason::NotYourSeat,
                "This seat belongs to a different player",
            ));
        }
    };
    let holds = game.seats().iter().any(|held| {
        held.id == seat
            && held.kind == api::SeatKind::Engine
            && held.holder() == Some(account.0.as_str())
            && held.number == named
    });
    if holds {
        Ok(())
    } else {
        Err(ApiProblem::new(
            Reason::NotYourSeat,
            "This seat belongs to a different player",
        ))
    }
}
