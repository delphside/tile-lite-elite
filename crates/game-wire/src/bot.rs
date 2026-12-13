//! One bot in one seat, the same code in the server and in a client.

use std::time::Duration;

use engine_core::{EngineAction, EnginePlayer, EngineRequest, GameEngine, Level, LevelError};
use rules_shared::{GameState, dictionary_by_name};

use crate::{
    GameId, GameLink, GameMessage, GameStatus, GameUpdate, GameView, SeatRack, SeatRef, SeatState,
    SubmitError,
};

/// Given a view of a game and the seat's engine player, decide whether it is
/// this seat's turn and what to do about it (71-06b, *What changes: who calls
/// it*). The same function in the server and in a client. `None` when the
/// seat is not on turn, or the view does not show this seat's rack, or the
/// game's dictionary is not one this build has.
pub fn take_turn(
    player: &mut dyn EnginePlayer,
    view: &GameView,
    seat: u8,
    budget: Option<Duration>,
) -> Option<GameMessage> {
    if view.status != GameStatus::Active || view.current_seat != seat {
        return None;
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
        })?;
    let rules = view.variant.rules();
    let dictionary = dictionary_by_name(&view.language)?;
    let state = GameState::from_board(view.board, &rules, dictionary);
    let response = player.choose_action(EngineRequest {
        state: &state,
        seat_number: seat,
        rack: &rack,
        rules: &rules,
        time_budget_ms: budget.map(|b| u64::try_from(b.as_millis()).unwrap_or(u64::MAX)),
    });
    Some(match response.action {
        EngineAction::Place(candidate) => GameMessage::Place { seat, candidate },
        EngineAction::Pass => GameMessage::Pass { seat },
        EngineAction::Exchange(tiles) => GameMessage::Exchange { seat, tiles },
        EngineAction::Resign => GameMessage::Resign { seat },
    })
}

/// One bot in one seat. Generic over the link, so the same code is the
/// server's `Bot<InProcessLink>` and a harness's bot over an external link,
/// each compiled for its link: no `dyn GameLink` anywhere. It never signs
/// in; its link did.
pub struct Bot<L: GameLink> {
    link: L,
    seat: SeatRef,
    player: Box<dyn EnginePlayer>,
    budget: Option<Duration>,
}

impl<L: GameLink> Bot<L> {
    /// Starts the engine at `level`, or at its default when `None`, so a
    /// level the engine refuses is caught before the bot plays.
    pub fn new(
        link: L,
        seat: SeatRef,
        engine: &dyn GameEngine,
        level: Option<Level>,
        budget: Option<Duration>,
    ) -> Result<Self, LevelError> {
        let player = engine.start(level.unwrap_or(engine.default_level()))?;
        Ok(Self {
            link,
            seat,
            player,
            budget,
        })
    }

    /// The object's loop. Its link is scoped to its own seat's game. It ends
    /// with the game, or when the game is removed or the link closes.
    pub async fn run(mut self) {
        while let Ok(update) = self.link.on_event().await {
            match update {
                GameUpdate::Game { view, .. } => {
                    if view.status.is_over() {
                        return;
                    }
                    let Some(number) = view.number_of(self.seat.seat) else {
                        continue;
                    };
                    if let Some(message) = take_turn(&mut *self.player, &view, number, self.budget)
                    {
                        send(&self.link, view.game_id.clone(), message).await;
                    }
                }
                GameUpdate::GameRemoved(_) => return,
                GameUpdate::Seats(_) => {} // never on an object's link
            }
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
