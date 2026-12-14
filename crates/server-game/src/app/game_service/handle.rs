//! The game's handle, with its lock out of reach.
//!
//! [`GameHandle`]'s lock is private to this module, and the methods that take
//! it are visible to [`super`] (the Game service) alone, so the compiler
//! refuses any other way into a game: a route, a sweep, the bot runner or a
//! job holds a handle and passes it to the service (`submit*`, `read_saved`).
//! The service's own lock functions (`lock_handle`, `read_handle` and
//! `lock_to_delete`) are private to it, as the handle's methods are, so no code
//! outside the service can take a game's lock by any route. That is how
//! docs/4.2.4's rule, that a reader never sees an unsaved change, holds by
//! construction.

use std::sync::Arc;

use tokio::sync::RwLock;

use super::{GameGuard, GameReadGuard};
use crate::game_state::GameSession;

/// One game, behind its own lock, shared by every task working on it. Many
/// tasks may read it at once; a task that changes it has the game alone.
#[derive(Clone)]
pub struct GameHandle(Arc<RwLock<GameSession>>);

impl GameHandle {
    /// A handle on a new game. Making one reads nothing, so `AppState` may.
    pub(in crate::app) fn new(game: GameSession) -> Self {
        Self(Arc::new(RwLock::new(game)))
    }

    /// The game's write lock, whether or not it was deleted.
    pub(super) async fn write(self) -> GameGuard {
        self.0.write_owned().await
    }

    /// The game's read lock, whether or not it was deleted or is unsaved.
    pub(super) async fn read(self) -> GameReadGuard {
        self.0.read_owned().await
    }

    /// The lock itself, for a test that asks about the lock (who waits on it,
    /// whether it is free). The one raw way in, and not compiled outside tests.
    #[cfg(test)]
    pub(in crate::app) fn raw(&self) -> &Arc<RwLock<GameSession>> {
        &self.0
    }
}
