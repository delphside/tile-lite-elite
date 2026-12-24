// Outside tests no code in server-game's library or binary may use `unsafe`: it
// could transmute a game's guard or handle back into the lock under it
// (app/game_service/handle.rs).
#![cfg_attr(not(test), forbid(unsafe_code))]

pub mod app;
pub mod display_name;
pub mod email;
pub mod game_state;
pub mod persistence;
pub mod stats;

#[cfg(test)]
mod tests_display_name;

pub use app::{AppState, SupportMailConfig, app_version, build_router, spawn_scheduler};
