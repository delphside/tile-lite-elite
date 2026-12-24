//! The game's handle and its guards, with the lock out of reach.
//!
//! [`GameHandle`]'s lock is private to this module, and the methods that take
//! it are visible to [`super`] (the Game service) alone. The guards the service
//! hands out, [`GameGuard`] and [`GameReadGuard`], are newtypes whose only
//! public face is `Deref` to the game (a `DerefMut` for the writer, which only
//! the service can be given): neither gives back the tokio guard or the
//! `Arc<RwLock<..>>` under it. Server-game's library and binary forbid
//! `unsafe` outside tests, so no transmute there can turn one back, and the
//! map of handles (`AppState::games`) is the crate's own, so no other crate
//! holds one. So the compiler refuses any other way into a game: a route, a
//! sweep, the bot runner or a job holds a handle and passes it to the service
//! (`submit*`, `read_saved`), and what it gets back is a view of the game,
//! never its lock. The service's own lock functions (`lock_handle`,
//! `read_handle` and `lock_to_delete`) are private to it, as the handle's
//! methods are. That is how docs/4.2.4's rule, that a reader never sees an
//! unsaved change, holds by construction.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

use crate::game_state::GameSession;

/// A game's lock, held for writing: the one guard that may change the game.
/// It owns its `Arc`, so it can outlive the map lookup that found it. Only the
/// service makes one; a test gets one through `AppState::lock_game`.
pub struct GameGuard(OwnedRwLockWriteGuard<GameSession>);

impl Deref for GameGuard {
    type Target = GameSession;

    fn deref(&self) -> &GameSession {
        &self.0
    }
}

impl DerefMut for GameGuard {
    fn deref_mut(&mut self) -> &mut GameSession {
        &mut self.0
    }
}

impl GameGuard {
    /// The lock itself, for a test that asks who waits on it. Not compiled
    /// outside tests.
    #[cfg(test)]
    pub(in crate::app) fn rwlock(&self) -> &Arc<RwLock<GameSession>> {
        OwnedRwLockWriteGuard::rwlock(&self.0)
    }
}

/// A game's lock, held for reading. It shares the game with other readers and
/// waits for a writer, so a path takes one only where it changes nothing.
pub struct GameReadGuard(OwnedRwLockReadGuard<GameSession>);

impl Deref for GameReadGuard {
    type Target = GameSession;

    fn deref(&self) -> &GameSession {
        &self.0
    }
}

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
        GameGuard(self.0.write_owned().await)
    }

    /// The game's read lock, whether or not it was deleted or is unsaved.
    pub(super) async fn read(self) -> GameReadGuard {
        GameReadGuard(self.0.read_owned().await)
    }

    /// The lock itself, for a test that asks about the lock (who waits on it,
    /// whether it is free). The one raw way in, and not compiled outside tests.
    #[cfg(test)]
    pub(in crate::app) fn raw(&self) -> &Arc<RwLock<GameSession>> {
        &self.0
    }
}
