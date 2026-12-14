use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use std::net::SocketAddr;

use api::Reason;
use api::{
    AdminGameSummaryDto, AdminResetPasswordRequest, ApiError, ChangePasswordRequest,
    CreateGameRequest, GameInvitationDto, InvitationStatus, LoginPlayerRequest, PlayerDto,
    PlayerSessionDto, PreviewMoveRequest, RegisterPlayerRequest, RequestPasswordResetRequest,
    ResetPasswordRequest, ValidateSessionRequest,
};
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{ConnectInfo, Path, Query, Request, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use sqlx::{Pool, Sqlite};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, Semaphore};
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::game_state::Viewer;
use crate::game_state::{
    ApplyError, EngineRegistry, GameCommand, GameEvent, GameSession, Invitation, MINIMUM_SEATS,
    Refusal, Resolved, Seat, SeatState, SystemMessage, ViewerAccess, now_unix_seconds,
    resolve_viewer_access,
};
use crate::persistence;
use crate::stats;
use game_wire::{GameMessage, PlayerId, SeatId};
use rules_shared::format_move_error;

// Handler modules split out of what was once one ~8.6k-line file. Each
// submodule does `use super::*;` to pull in this module's imports,
// `AppState`, and its sibling handlers/helpers; `build_router` wires them
// together. See docs/1.2-components-and-interactions.md.
mod admin;
mod auth;
mod bot_list;
mod bots;
mod catalog;
mod common;
pub(crate) mod error;
mod events;
mod game_service;
mod games;
mod invitations;
mod messages;
mod metrics;
mod ratings;
mod routes;
mod scheduler;
mod scheduler_jobs;
mod support_mail;
mod sweeps_capacity;
mod sweeps_game;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_account_lifecycle;
#[cfg(test)]
mod tests_bot_accounts;
#[cfg(test)]
mod tests_bots;
#[cfg(test)]
mod tests_engine_limit;
#[cfg(test)]
mod tests_errors;
#[cfg(test)]
mod tests_event_stream;
#[cfg(test)]
mod tests_game_list;
#[cfg(test)]
mod tests_game_lock;
#[cfg(test)]
mod tests_game_service;
#[cfg(test)]
mod tests_hardening;
#[cfg(test)]
mod tests_lifecycle;
#[cfg(test)]
mod tests_messages;
#[cfg(test)]
mod tests_metrics;
#[cfg(test)]
mod tests_rating_editions;
#[cfg(test)]
mod tests_rename;
#[cfg(test)]
mod tests_routes;
#[cfg(test)]
mod tests_send;
mod throttle;

use self::admin::*;
use self::auth::*;
use self::catalog::*;
use self::common::*;
use self::error::*;
use self::events::*;
use self::game_service::*;
use self::games::*;
use self::invitations::*;
use self::messages::*;
use self::ratings::*;
use self::sweeps_capacity::*;
use self::sweeps_game::*;

pub use self::bot_list::{BOTS_SETTING, BotList, BotListError, ListedBot};
pub use self::scheduler_jobs::spawn_scheduler;
pub use self::support_mail::SupportMailConfig;

/// One game, behind its own lock, shared by every task working on it. Many
/// tasks may read it at once; a task that changes it has the game alone.
pub type GameHandle = Arc<RwLock<GameSession>>;

/// A game's lock, held for writing: the one guard that may change the game.
/// It owns its `Arc`, so it can outlive the map lookup that found it.
pub type GameGuard = OwnedRwLockWriteGuard<GameSession>;

/// A game's lock, held for reading. It shares the game with other readers and
/// waits for a writer, so a path takes one only where it changes nothing.
pub type GameReadGuard = OwnedRwLockReadGuard<GameSession>;

#[derive(Clone)]
pub struct AppState {
    pub db: Pool<Sqlite>,
    /// Every game in memory, each behind its own lock.
    ///
    /// **Lock order is map, then game.** The map's lock is held only to find,
    /// insert or remove an entry (`game_handle`, `insert_game`,
    /// `retire_game`) and never across an `.await` on a game, so no task can
    /// wait on a game while holding the map. That is what lets the deleter
    /// remove an entry while it holds the game's lock (`retire_game`), the one
    /// place a game's lock is held when the map's is taken. No task holds two
    /// games' locks at once.
    pub games: Arc<RwLock<HashMap<String, GameHandle>>>,
    /// Each game's `watch` channel (71-06, *How the Event stream uses
    /// watch*), by game ID: made with the game ([`AppState::insert_game`], and
    /// at start-up for the games loaded), closed with a `Removed` value when
    /// the game is deleted ([`delete_game`]). Held under a plain mutex, never
    /// across an `.await`, so it sits outside the map-then-game lock order.
    pub(crate) feeds: Arc<std::sync::Mutex<HashMap<String, tokio::sync::watch::Sender<Feed>>>>,
    /// Set when the server begins to stop, so each open WebSocket can say
    /// *going away* (1001) rather than vanish. See `begin_shutdown`.
    pub(crate) shutdown: tokio::sync::watch::Sender<bool>,
    pub engines: EngineRegistry,
    /// The bots the server runs, each with the account it plays as
    /// (`TILE_LITE_ELITE_BOTS`, 71-06b), resolved when the state is made.
    pub bot_list: Arc<BotList>,
    /// Where the web client is actually served from — needed server-side
    /// only for building an absolute link into a password-reset email
    /// (`{public_base_url}/reset-password?token=...`). Everything else the
    /// server does is host-agnostic (see `TILE_LITE_ELITE_API_BASE_URL`'s
    /// own doc comment in `docs/4.1-configuration.md` for why the *client* doesn't
    /// need this baked in), so this field exists solely for that one link.
    pub public_base_url: String,
    pub email: crate::email::EmailConfig,
    /// Captured once, right after migrations run — see
    /// `persistence::applied_schema_version` for why it can't change later
    /// and what the deploy script does with it.
    pub schema_version: Option<i64>,
    /// How many password hashes may run at once.
    ///
    /// Argon2 is deliberately memory-hard — `Argon2::default()` is the OWASP
    /// profile, 19 MiB and two passes per hash — which is the property that
    /// makes stored hashes expensive to attack, and the reason unbounded
    /// concurrency here is dangerous. On the production VM (2 CPUs, ~438 MB
    /// free) roughly 23 simultaneous hashes exhaust memory, and hashing on
    /// the blocking pool would otherwise be bounded only by tokio's default
    /// 512 threads.
    ///
    /// A semaphore rather than a smaller pool: engine search shares that
    /// pool, and each workload wants its own bound. See `engine_limit`.
    pub hash_limit: Arc<Semaphore>,
    /// How many engine move searches may run at once. Every bot takes a permit
    /// before its search starts (`bots`, 71-06): without a bound, ten
    /// concurrent games meant ten blocking threads competing for two cores, and
    /// a bot harness (#10) makes that the normal case rather than the unlucky
    /// one.
    pub engine_limit: Arc<Semaphore>,
    /// How long a search gets once it holds a permit (`ENGINE_TURN_TIMEOUT`);
    /// a field so a test can shorten it.
    pub(crate) engine_turn_timeout: Duration,
    /// The seats with a bot running (`bots`).
    pub(crate) bots: Arc<bots::RunningBots>,
    /// When each scheduled job (#400) last completed a pass, and how many
    /// items on that pass errored. Empty until `spawn_scheduler` runs a job
    /// for the first time — read by `admin_scheduler_health`, never written
    /// outside `scheduler::run_once`.
    pub(crate) scheduler_health: scheduler::SchedulerHealth,
    /// The service desk's mail poller (`support_mail.rs`). `None` when its
    /// two settings are not both present, and then its job is not scheduled.
    pub(crate) support_mail: Option<Arc<support_mail::SupportMail>>,
    /// What the server has counted of its own symptoms since this state was
    /// made (#402 R3): written by `metrics::count_response`, read by
    /// `admin_metrics`. In the state and not a `static`, so each test has its
    /// own.
    pub(crate) metrics: Arc<metrics::Metrics>,
    /// Errors the next saves fail with, one for each, in order: a test's way
    /// to fail a save the database would not (D69).
    #[cfg(test)]
    pub(crate) save_failures: Arc<std::sync::Mutex<std::collections::VecDeque<sqlx::Error>>>,
}

/// Read a concurrency limit from the environment, falling back to a default
/// tuned for the production VM's two cores. Nonsense values fall back rather
/// than failing: a typo in an environment variable should not stop the
/// server booting, and the default is always safe.
fn concurrency_from_env(var: &str, default: usize) -> usize {
    std::env::var(var)
        .ok()
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

/// Why the server could not be made: the database, or the list of bots.
#[derive(Debug)]
pub enum StartError {
    Database(sqlx::Error),
    /// `TILE_LITE_ELITE_BOTS` names what cannot be run; the error names the
    /// setting.
    BotList(BotListError),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database(error) => write!(f, "the database could not be opened: {error}"),
            Self::BotList(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for StartError {}

impl From<sqlx::Error> for StartError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<BotListError> for StartError {
    fn from(error: BotListError) -> Self {
        Self::BotList(error)
    }
}

impl AppState {
    /// The server, with its bots from `TILE_LITE_ELITE_BOTS`.
    pub async fn new(
        database_url: &str,
        public_base_url: String,
        email: crate::email::EmailConfig,
    ) -> Result<Self, StartError> {
        let bots = std::env::var(BOTS_SETTING).ok();
        Self::new_with_bots(database_url, public_base_url, email, bots.as_deref()).await
    }

    /// [`AppState::new`] with the setting's value given, which a test uses
    /// rather than the process's environment. A list that cannot be run is
    /// refused here, so the server does not start (71-06b, G4).
    pub async fn new_with_bots(
        database_url: &str,
        public_base_url: String,
        email: crate::email::EmailConfig,
        bots: Option<&str>,
    ) -> Result<Self, StartError> {
        let db = persistence::connect(database_url).await?;
        let schema_version = persistence::applied_schema_version(&db).await?;
        let engines = EngineRegistry::default();
        persistence::upsert_engine_profiles(&db, &engines.metadata()).await?;
        let bot_list = Arc::new(BotList::resolve(bots, &db, &engines).await?);

        let mut games = HashMap::new();
        for id in persistence::list_game_ids(&db).await? {
            if let Some(game) = persistence::load_game(&db, &id).await? {
                games.insert(id, Arc::new(RwLock::new(game)));
            }
        }

        let feeds = Arc::new(std::sync::Mutex::new(HashMap::new()));
        for id in games.keys() {
            events::open_feed(&feeds, id);
        }

        let (shutdown, _) = tokio::sync::watch::channel(false);

        // Defaults sized for the production VM: 2 CPUs, ~438 MB free. Four
        // concurrent hashes is ~76 MB and keeps both cores busy without
        // starving anything else; two engine searches match the core count,
        // since a search is pure computation with nothing to overlap.
        let hash_limit = Arc::new(Semaphore::new(concurrency_from_env(
            "TILE_LITE_ELITE_HASH_CONCURRENCY",
            4,
        )));
        let engine_limit = Arc::new(Semaphore::new(concurrency_from_env(
            "TILE_LITE_ELITE_ENGINE_CONCURRENCY",
            2,
        )));

        Ok(Self {
            db,
            games: Arc::new(RwLock::new(games)),
            feeds,
            shutdown,
            engines,
            bot_list,
            public_base_url,
            email,
            schema_version,
            hash_limit,
            engine_limit,
            engine_turn_timeout: bots::ENGINE_TURN_TIMEOUT,
            bots: Arc::default(),
            scheduler_health: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            support_mail: None,
            metrics: Arc::new(metrics::Metrics::new()),
            #[cfg(test)]
            save_failures: Arc::default(),
        })
    }

    /// The game's handle, found under the map's lock and returned with the
    /// lock released. The game is not locked, and may be deleted before it
    /// is: take it through `lock_handle`.
    pub(crate) async fn game_handle(&self, game_id: &str) -> Option<GameHandle> {
        self.games.read().await.get(game_id).cloned()
    }

    /// Every game's handle, for a pass that visits the games one at a time.
    pub(crate) async fn game_handles(&self) -> Vec<GameHandle> {
        self.games.read().await.values().cloned().collect()
    }

    /// Locks the game for writing, or `None` where there is no such game: not
    /// in the map, or deleted while this task waited for its lock.
    #[cfg(test)]
    pub(crate) async fn lock_game(&self, game_id: &str) -> Option<GameGuard> {
        lock_handle(self.game_handle(game_id).await?).await
    }

    /// Locks the game for reading, as it is stored: `Ok(None)` where there is
    /// no such game (see `lock_game`), and **503 where the game is stuck**
    /// (71-03, D69). A game a failed save left `unsaved` is reloaded first,
    /// under its write lock, so a reader never sees a change that did not
    /// happen; if the reload fails too the reader is told to try again, and
    /// never given the in-memory game, which is ahead of the database. For a
    /// path that changes nothing; every reader of a game comes through here or
    /// [`game_service::read_saved`].
    pub(crate) async fn read_saved_game(
        &self,
        game_id: &str,
    ) -> Result<Option<GameReadGuard>, ApiProblem> {
        match self.game_handle(game_id).await {
            Some(handle) => game_service::read_saved(self, handle).await,
            None => Ok(None),
        }
    }

    /// `read_saved_game` for a test that expects the game to be there and
    /// readable.
    #[cfg(test)]
    pub(crate) async fn read_game(&self, game_id: &str) -> Option<GameReadGuard> {
        self.read_saved_game(game_id).await.ok().flatten()
    }

    /// Puts a new game in the map, and returns its handle.
    pub(crate) async fn insert_game(&self, game: GameSession) -> GameHandle {
        let id = game.id.clone();
        events::open_feed(&self.feeds, &id);
        let handle = Arc::new(RwLock::new(game));
        self.games.write().await.insert(id, handle.clone());
        handle
    }

    /// Tells every open WebSocket the server is stopping: each closes with
    /// 1001, *going away*, which a client reads as "reconnect", not as a
    /// failure. `main` calls it when the stop signal arrives. **It then waits
    /// `SHUTDOWN_GRACE`**: the listener's graceful drain waits for ordinary
    /// requests only (hyper does not wait for an upgraded connection, whose
    /// task is the application's), so without the wait the process could exit
    /// before a socket had written its close frame.
    pub async fn begin_shutdown(&self) {
        let _ = self.shutdown.send(true);
        tokio::time::sleep(events::SHUTDOWN_GRACE).await;
    }

    /// Switches the support-mail poller on when `main.rs` found its settings.
    /// A method rather than an `AppState::new` argument, so the tests that
    /// build a state without it need not name it.
    pub fn with_support_mail(mut self, config: Option<SupportMailConfig>) -> Self {
        self.support_mail = config.map(|config| Arc::new(support_mail::SupportMail::new(config)));
        self
    }
}

/// Locks a game found earlier for writing. `None` where the game was deleted
/// meanwhile: the deleter holds the game's write lock while it sets `deleted`,
/// so a task that waited for the lock finds the flag, and answers as for a
/// game that does not exist.
pub(crate) async fn lock_handle(handle: GameHandle) -> Option<GameGuard> {
    let guard = handle.write_owned().await;
    (!guard.deleted).then_some(guard)
}

/// `lock_handle` for reading, with the same check of `deleted`: a reader of a
/// deleted game answers as for one that does not exist.
pub(crate) async fn read_handle(handle: GameHandle) -> Option<GameReadGuard> {
    let guard = handle.read_owned().await;
    (!guard.deleted).then_some(guard)
}

/// The deleter's last step, with the game's lock held: marks the game
/// `deleted` and removes it from the map. Any task already holding its handle
/// finds the flag when it gets the lock (`lock_handle`) and saves nothing.
pub(crate) async fn retire_game(state: &AppState, game: &mut GameGuard) {
    game.deleted = true;
    state.games.write().await.remove(&game.id);
}

/// The one way a game is deleted, shared by the admin route and the sweep.
/// Deletes its rows, then retires it from memory, under the game's write lock,
/// so a save already in progress finishes first and a later message finds the
/// flag. **It is also what tells the game's subscribers**: it closes the game's
/// channel with `Removed` once the game is gone, so a caller does not. `Ok(false)` where the
/// database has no such game, which leaves the map as it was and sends
/// nothing. A failed delete leaves the game live.
pub(crate) async fn delete_game(state: &AppState, game_id: &str) -> Result<bool, sqlx::Error> {
    Ok(delete_game_unless(state, game_id, false).await? == Deletion::Deleted)
}

/// What deleting a game came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Deletion {
    Deleted,
    /// The database has no such game.
    NoSuchGame,
    /// The game is `Active` and the caller refuses to delete one in play
    /// (ADM-2): nothing was changed.
    InPlay,
}

/// [`delete_game`], which refuses a game in play where `refuse_in_play`: the
/// status is read under the game's write lock, so a game cannot start between
/// the check and the deletion.
pub(crate) async fn delete_game_unless(
    state: &AppState,
    game_id: &str,
    refuse_in_play: bool,
) -> Result<Deletion, sqlx::Error> {
    let mut guard = match state.game_handle(game_id).await {
        Some(handle) => Some(handle.write_owned().await),
        None => None,
    };
    // A game a failed save left unsaved is reloaded before its status is read,
    // as `run` does: the status in memory is ahead of the database.
    let mut skip_in_play_check = false;
    if let Some(game) = guard.as_mut()
        && !game.deleted
        && game.is_unsaved()
    {
        match game_service::reload(state, game).await {
            Ok(()) => {}
            // No stored row: there is no status to read, so the in-play check is
            // skipped and the deletion below answers "no such game".
            Err(sqlx::Error::RowNotFound) => skip_in_play_check = true,
            Err(error) => return Err(error),
        }
    }
    if refuse_in_play
        && !skip_in_play_check
        && guard
            .as_ref()
            .is_some_and(|game| !game.deleted && game.status == api::GameStatus::Active)
    {
        return Ok(Deletion::InPlay);
    }
    let deleted = persistence::delete_game(&state.db, game_id).await?;
    if deleted && let Some(guard) = guard.as_mut() {
        retire_game(state, guard).await;
    }
    if deleted {
        events::close_feed(&state.feeds, game_id);
    }
    Ok(if deleted {
        Deletion::Deleted
    } else {
        Deletion::NoSuchGame
    })
}

pub fn build_router(state: AppState) -> Router {
    build_router_with(state, Router::new())
}

/// `build_router`, with `extra` routes merged in before the layers go on, so a
/// test can add a route that panics or answers oddly and meet the same
/// middleware production does. Production passes none.
fn build_router_with(state: AppState, extra: Router<AppState>) -> Router {
    use routes::{Access, Limit};

    // Every route is registered from `routes::all`, where it declares who may
    // call it and which limiter it sits behind; this only assembles the tiers.
    //
    // Admin is outside every limiter: it is loopback-only, so the only caller
    // is the operator, and throttling them mid-cleanup helps nobody. The guard
    // enforces that whatever TILE_LITE_ELITE_BIND is set to
    // (docs/3.2-development.md documents binding to 0.0.0.0 for LAN play,
    // which would otherwise expose these to the whole LAN too).
    let admin_routes = routes::router(|route| route.access == Access::Loopback)
        .layer(middleware::from_fn(require_loopback));

    let registration_routes =
        throttle::registration(routes::router(|route| route.limit == Limit::Registration));
    let heavy_auth_routes =
        throttle::heavy_auth(routes::router(|route| route.limit == Limit::HeavyAuth));
    let player_routes = routes::router(|route| route.limit == Limit::Authenticated);

    // Everything a caller does once signed in, keyed by session, then a floor
    // under the lot.
    let limited = throttle::global(
        registration_routes
            .merge(heavy_auth_routes)
            .merge(throttle::authenticated(player_routes)),
    );

    // `/health`, with no limit of any kind: a health check that fails under
    // load reports an outage that is not happening, and the deploy would roll
    // back a release that was merely busy.
    let unlimited =
        routes::router(|route| route.limit == Limit::Unlimited && route.access != Access::Loopback);

    Router::new()
        .merge(unlimited)
        .merge(limited)
        .merge(admin_routes)
        .merge(extra)
        // **Every response is a result** (docs/1.10): axum's own rejections are
        // rewritten into the Problem Details body, innermost so that a handler's
        // own `ApiProblem` is left as it is, and a panic answers 500 with the
        // body instead of dropping the connection, which a client would retry
        // as a blip.
        .layer(middleware::map_response(rewrite_framework_errors))
        .layer(tower_http::catch_panic::CatchPanicLayer::custom(
            panic_response,
        ))
        .layer(CorsLayer::permissive())
        // Every response says which build produced it, so a client can notice
        // that the server has moved without asking a question of its own. It
        // is a header rather than a body field because it belongs to *any*
        // response, not to one endpoint: putting it in `/health` would mean
        // clients polling `/health` on a timer to learn about an event that
        // happens a few times a week.
        //
        // A client compares this against its own build id and, if they differ,
        // confirms against `/version.txt` before reloading — that file is
        // served alongside the bundle, so it knows what is *actually* being
        // served, which this header cannot. See docs/3.3 and `crates/ui`'s
        // `note_server_build`.
        //
        // Omitted entirely on a build with no id (a local `cargo run`), since
        // "I cannot tell you" is better said by silence than by a value that
        // never changes.
        .layer(build_id_header())
        // One INFO-level span per request (method, path, status, latency)
        // with no per-handler code — this alone covers "what happened and
        // when" for the whole HTTP surface; the tracing calls sprinkled
        // through individual handlers below are for the *why* on top of it
        // (which player, which game, why a request was rejected).
        .layer(TraceLayer::new_for_http())
        // Counts the response the caller will see: outside the panic layer and
        // the rewrite, so a panic's 500, axum's rewritten 400 and a CORS
        // preflight's answer are all counted, and inside the request ID, which
        // it does not need (#402 R3).
        .layer(middleware::from_fn_with_state(
            state.metrics.clone(),
            metrics::count_response,
        ))
        // Outermost, so that every layer above and every response, a CORS
        // preflight and a panic's 500 included, runs inside the request's ID.
        .layer(middleware::from_fn(request_id_layer))
        .with_state(state)
}

/// The build this server was compiled from — the same id `app_version` appends,
/// on its own rather than with the release number, because what a client needs
/// is "is this the code I have", and the id answers that exactly.
pub(crate) const BUILD_ID: Option<&str> = option_env!("TILE_LITE_ELITE_BUILD_ID");

/// Stamps `x-build-id` on every response. `Option` so an unidentified build
/// sets no header at all rather than a misleading constant.
fn build_id_header()
-> tower_http::set_header::SetResponseHeaderLayer<Option<axum::http::HeaderValue>> {
    build_id_header_for(BUILD_ID)
}

/// Split from `build_id_header` so the behaviour can be tested. `BUILD_ID` is
/// fixed at compile time and unset under `cargo test`, so a test that went
/// through it could only ever observe the empty case — which is the half that
/// matters least.
fn build_id_header_for(
    id: Option<&str>,
) -> tower_http::set_header::SetResponseHeaderLayer<Option<axum::http::HeaderValue>> {
    tower_http::set_header::SetResponseHeaderLayer::overriding(
        axum::http::HeaderName::from_static("x-build-id"),
        match id {
            Some(id) if !id.is_empty() => axum::http::HeaderValue::from_str(id).ok(),
            _ => None,
        },
    )
}

/// The `Major.Minor.Patch` release version from Cargo.toml, plus an
/// optional build identifier appended as SemVer build metadata (`+<id>`)
/// when `TILE_LITE_ELITE_BUILD_ID` is set at compile time — e.g. a git short
/// SHA or CI run number, for telling internal/test builds apart. A
/// production release simply doesn't set that var, so it shows only the
/// three numbers. Distinct from `api::API_VERSION`: this is the build
/// identity, not the wire-contract version clients check on connect.
/// Logged at startup (`main.rs`) and served at `/health` — the latter is
/// what lets `scripts/deploy-preview.sh at prod` find out which commit is
/// actually live without SSHing in.
pub fn app_version() -> String {
    format_app_version(
        env!("CARGO_PKG_VERSION"),
        option_env!("TILE_LITE_ELITE_BUILD_ID"),
    )
}

fn format_app_version(pkg_version: &str, build_id: Option<&str>) -> String {
    match build_id {
        Some(id) if !id.is_empty() => format!("{pkg_version}+{id}"),
        _ => pkg_version.to_string(),
    }
}
