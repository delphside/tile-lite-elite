//! Engine searches are bounded by `engine_limit` (D62).
//!
//! Rules: #71's design, *How the engine uses the blocking pool*: every search
//! takes a permit before it starts; the permit moves into the blocking thread
//! and is released only when the engine returns, not when the time runs out;
//! `ENGINE_TURN_TIMEOUT` starts once the permit is held.
//!
//! The tests seat a probe engine, which records how many searches are inside
//! it at once and can be held until the test lets it go.
use super::tests::{create_test_state, test_database_url};
use super::tests_game_lock::another_game;
use super::*;
use api::GameStatus;
use engine_core::{
    EngineAction, EngineDiagnostics, EngineMetadata, EngineRequest, EngineResponse, GameEngine,
    GreedyEngine, Level, LevelError,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const FINISHES: Duration = Duration::from_secs(10);
const STILL_WAITING: Duration = Duration::from_millis(300);

struct ProbeEngine {
    metadata: EngineMetadata,
    /// Searches inside `choose_action` now, and the most there have been.
    inside: AtomicUsize,
    peak: AtomicUsize,
    /// How long each search takes, unless `held`.
    search_time: Duration,
    /// While set, a search does not return.
    held: AtomicBool,
}

impl ProbeEngine {
    fn new(search_time: Duration, held: bool) -> Arc<Self> {
        let mut metadata = GreedyEngine::new().metadata().clone();
        metadata.id = "probe".to_string();
        Arc::new(Self {
            metadata,
            inside: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            search_time,
            held: AtomicBool::new(held),
        })
    }
}

impl GameEngine for ProbeEngine {
    fn metadata(&self) -> &EngineMetadata {
        &self.metadata
    }

    fn choose_action(&self, _request: EngineRequest<'_>) -> EngineResponse {
        let now = self.inside.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(self.search_time);
        while self.held.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.inside.fetch_sub(1, Ordering::SeqCst);
        EngineResponse {
            action: EngineAction::Pass,
            diagnostics: EngineDiagnostics::default(),
        }
    }

    fn max_level(&self) -> Level {
        Level(1)
    }

    fn default_level(&self) -> Level {
        Level(1)
    }

    fn start(&self, _level: Level) -> Result<Box<dyn engine_core::EnginePlayer>, LevelError> {
        unreachable!("the as-is call is the one under test")
    }
}

/// Lets a held probe go when the test ends, however it ends: a search still
/// inside the engine would keep the test runtime from shutting down.
struct ReleaseOnDrop(Arc<ProbeEngine>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.held.store(false, Ordering::SeqCst);
    }
}

/// A state whose engine registry holds the probe, and whose limit is `permits`.
async fn state_with(probe: &Arc<ProbeEngine>, permits: usize) -> AppState {
    let mut state = create_test_state(&test_database_url()).await;
    state.engines.engines.push(probe.clone());
    state.engine_limit = Arc::new(Semaphore::new(permits));
    state
}

/// A new game with the probe in its engine seat, put on turn as it is when a
/// human's move has just passed the turn to it.
async fn game_with_probe_on_turn(state: &AppState, creator: &str) -> String {
    let (created, _) = another_game(build_router(state.clone()), creator).await;
    let mut game = state.lock_game(&created.id).await.expect("the game exists");
    game.status = GameStatus::Active;
    game.current_seat = 1;
    game.participants[1].engine_id = Some("probe".to_string());
    created.id
}

/// One search, as `run_engine_turns` makes it: the game's lock held across it.
async fn search(state: &AppState, game_id: &str, timeout: Duration) -> bool {
    let mut game = state.lock_game(game_id).await.expect("the game exists");
    game.maybe_run_engine_turn(&state.engines, &state.engine_limit, timeout)
        .await
        .expect("the turn should be taken")
}

#[tokio::test]
async fn with_one_permit_two_games_do_not_search_at_once() {
    let probe = ProbeEngine::new(Duration::from_millis(150), false);
    let state = state_with(&probe, 1).await;
    let one = game_with_probe_on_turn(&state, "Gwen").await;
    let two = game_with_probe_on_turn(&state, "Hugo").await;

    let (a, b) = tokio::time::timeout(FINISHES, async {
        tokio::join!(
            search(&state, &one, FINISHES),
            search(&state, &two, FINISHES)
        )
    })
    .await
    .expect("both searches should finish");

    assert!(a && b, "both engines took their turn");
    assert_eq!(
        probe.peak.load(Ordering::SeqCst),
        1,
        "one permit means one search inside the engine at a time"
    );
}

#[tokio::test]
async fn a_search_that_timed_out_keeps_its_permit_until_the_engine_returns() {
    // The engine does not return until the test lets it.
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1).await;
    let one = game_with_probe_on_turn(&state, "Iris").await;
    let two = game_with_probe_on_turn(&state, "Jude").await;

    // The first search runs out of time and the seat auto-passes.
    let advanced = tokio::time::timeout(FINISHES, search(&state, &one, Duration::from_millis(100)))
        .await
        .expect("a search past its time must not hang the turn");
    assert!(advanced, "the seat auto-passed");
    assert_eq!(
        state.engine_limit.available_permits(),
        0,
        "the engine is still running, so its permit is still held"
    );

    // So a second search waits, and its own time has not started.
    let waiting = tokio::spawn({
        let state = state.clone();
        let two = two.clone();
        async move { search(&state, &two, FINISHES).await }
    });
    tokio::time::sleep(STILL_WAITING).await;
    assert!(
        !waiting.is_finished(),
        "the second search waits for a permit"
    );
    assert_eq!(probe.peak.load(Ordering::SeqCst), 1);

    // The engine returns: the permit is released and the second search runs.
    probe.held.store(false, Ordering::SeqCst);
    assert!(
        tokio::time::timeout(FINISHES, waiting)
            .await
            .expect("the second search should get the permit")
            .unwrap()
    );
    tokio::time::timeout(FINISHES, async {
        while state.engine_limit.available_permits() < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the permit should come back when the engine returns");
}
