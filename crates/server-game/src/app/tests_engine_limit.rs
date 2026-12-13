//! Engine searches are bounded by `engine_limit` (D62).
//!
//! Rules: #71's design, *How the engine uses the blocking pool*: every search
//! takes a permit before it starts; the permit moves into the blocking thread
//! and is released only when the engine returns, not when the time runs out;
//! `ENGINE_TURN_TIMEOUT` starts once the permit is held; and no game's lock is
//! held while a search waits for its permit or runs (71-03, *How the version
//! uses Tokio*).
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
    game.put_in_play();
    game.current_seat = 1;
    game.seats_mut()[1].engine_id = Some("probe".to_string());
    created.id
}

/// One search, as `run_engine_turns` makes it: no game's lock held across it.
async fn search(state: &AppState, game_id: &str, timeout: Duration) -> bool {
    run_engine_turn(state, game_id, timeout)
        .await
        .expect("the turn should be taken")
        .is_some()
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

/// R6-1. A game queued for a permit, and one whose engine is searching, hold
/// no lock: reads of either, a listing over every game and the overdue-turn
/// sweep all finish while the only permit is taken.
#[tokio::test]
async fn a_game_queued_for_a_permit_blocks_no_reader_listing_or_sweep() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1).await;
    let a = game_with_probe_on_turn(&state, "Kit").await;
    let b = game_with_probe_on_turn(&state, "Lena").await;

    // A's engine takes the permit and does not return; B queues behind it.
    let searching = tokio::spawn({
        let (state, a) = (state.clone(), a.clone());
        async move { search(&state, &a, FINISHES).await }
    });
    tokio::time::timeout(FINISHES, async {
        while probe.inside.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("A's engine should be searching");
    let queued = tokio::spawn({
        let (state, b) = (state.clone(), b.clone());
        async move { search(&state, &b, FINISHES).await }
    });
    tokio::time::sleep(STILL_WAITING).await;
    assert!(!queued.is_finished(), "B waits for the permit");

    tokio::time::timeout(Duration::from_secs(2), async {
        assert!(
            state.read_game(&b).await.is_some(),
            "B can be read while it queues"
        );
        assert!(
            state.read_game(&a).await.is_some(),
            "A can be read while its engine searches"
        );
        let mut seen = 0;
        for handle in state.game_handles().await {
            if read_handle(handle).await.is_some() {
                seen += 1;
            }
        }
        assert!(seen >= 2, "a listing reaches every game");
        expire_overdue_turns(&state).await;
        assert!(
            state.lock_game(&b).await.is_some(),
            "B can be locked to write"
        );
    })
    .await
    .expect("nothing may wait on a game that is searching or queued");

    probe.held.store(false, Ordering::SeqCst);
    assert!(
        tokio::time::timeout(FINISHES, searching)
            .await
            .unwrap()
            .unwrap()
    );
    assert!(
        tokio::time::timeout(FINISHES, queued)
            .await
            .unwrap()
            .unwrap()
    );
}

/// R6-2. A search's time starts when it holds the permit, not when it joins
/// the queue: one that queued for longer than its whole budget still gets the
/// engine's own answer, and is not auto-passed.
#[tokio::test]
async fn the_time_limit_starts_only_once_the_permit_is_held() {
    // A search takes 40 ms of its own, which an auto-pass for time spent
    // queued would not record: it would stop the search at once.
    let search_time = Duration::from_millis(40);
    let probe = ProbeEngine::new(search_time, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1).await;
    let one = game_with_probe_on_turn(&state, "Mona").await;
    let two = game_with_probe_on_turn(&state, "Nils").await;

    // One's search overruns and keeps the permit while its engine is held.
    assert!(search(&state, &one, Duration::from_millis(100)).await);

    let budget = Duration::from_millis(150);
    let queued = tokio::spawn({
        let (state, two) = (state.clone(), two.clone());
        async move { search(&state, &two, budget).await }
    });
    tokio::time::sleep(budget * 3).await;
    assert!(
        !queued.is_finished(),
        "two is still queued, past its budget"
    );

    probe.held.store(false, Ordering::SeqCst);
    assert!(
        tokio::time::timeout(FINISHES, queued)
            .await
            .unwrap()
            .unwrap()
    );

    let game = state.read_game(&two).await.expect("the game exists");
    let elapsed_us = game
        .moves
        .last()
        .and_then(|record| record.elapsed_us)
        .expect("the pass recorded how long the search took");
    assert!(
        elapsed_us >= search_time.as_micros() as u64,
        "the search ran to its end ({elapsed_us} us), which an auto-pass for time spent queued \
         would have cut short"
    );
    assert!(
        elapsed_us < budget.as_micros() as u64,
        "the engine answered inside its budget ({elapsed_us} us), so it was not auto-passed \
         for the time spent queued"
    );
}

/// R7-1. The turn is checked again under the write guard: an answer for a
/// position that moved on while the engine searched is dropped, and nothing
/// is applied.
#[tokio::test]
async fn an_answer_for_a_position_that_moved_on_is_dropped() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1).await;
    let id = game_with_probe_on_turn(&state, "Olga").await;

    let searching = tokio::spawn({
        let (state, id) = (state.clone(), id.clone());
        async move { search(&state, &id, FINISHES).await }
    });
    tokio::time::timeout(FINISHES, async {
        while probe.inside.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the engine should be searching");

    // Meanwhile the engine's seat is force-resigned: the game is over.
    let (moves, version) = {
        let mut game = state.lock_game(&id).await.expect("the game exists");
        game.apply(
            GameCommand::player(GameMessage::ForceResign { seat: 1 }),
            now_unix_seconds(),
        )
        .expect("the creator's override resigns the engine's seat");
        assert_eq!(game.status, GameStatus::Finished);
        (game.moves.len(), game.version())
    };

    probe.held.store(false, Ordering::SeqCst);
    let applied = tokio::time::timeout(FINISHES, searching)
        .await
        .expect("the search should return")
        .expect("the task should not panic");
    assert!(!applied, "the stale answer is dropped, not applied");

    let game = state.read_game(&id).await.expect("the game exists");
    assert_eq!(game.moves.len(), moves, "no move was recorded");
    assert_eq!(game.version(), version, "the version did not move");
}

/// R8-1. The re-check compares the turn as well as the seat: the same engine
/// seat on turn again, at a later turn, is a new position, so the old answer
/// is dropped.
#[tokio::test]
async fn an_answer_for_an_earlier_turn_of_the_same_engine_seat_is_dropped() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1).await;
    let id = game_with_probe_on_turn(&state, "Quin").await;

    let searching = tokio::spawn({
        let (state, id) = (state.clone(), id.clone());
        async move { search(&state, &id, FINISHES).await }
    });
    tokio::time::timeout(FINISHES, async {
        while probe.inside.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the engine should be searching");

    // Meanwhile two turns pass and the same engine seat is on turn again.
    let (moves, version) = {
        let mut game = state.lock_game(&id).await.expect("the game exists");
        game.advance_turns_for_test(2);
        assert_eq!(game.engine_on_turn(), Some((1, game.turn())));
        (game.moves.len(), game.version())
    };

    probe.held.store(false, Ordering::SeqCst);
    let applied = tokio::time::timeout(FINISHES, searching)
        .await
        .expect("the search should return")
        .expect("the task should not panic");
    assert!(!applied, "the answer for the earlier turn is dropped");

    let game = state.read_game(&id).await.expect("the game exists");
    assert_eq!(game.moves.len(), moves, "no move was recorded");
    assert_eq!(game.version(), version, "the version did not move");
}

/// R7-4. A stale answer does not end the engine loop: the turn passed to
/// another engine, which is triggered.
#[tokio::test]
async fn a_stale_answer_does_not_end_the_engine_loop() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1).await;
    let id = game_with_probe_on_turn(&state, "Pia").await;
    {
        // Seat 0 is an engine too, so the turn can pass to it.
        let mut game = state.lock_game(&id).await.expect("the game exists");
        let seat = &mut game.seats_mut()[0];
        seat.kind = api::SeatKind::Engine;
        seat.engine_id = Some("greedy-v1".to_string());
    }

    let looping = tokio::spawn({
        let (state, id) = (state.clone(), id.clone());
        async move { run_engine_turns(&state, &id).await.is_ok() }
    });
    tokio::time::timeout(FINISHES, async {
        while probe.inside.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the probe should be searching");

    // The turn passes to seat 0 while the probe searches.
    {
        let mut game = state.lock_game(&id).await.expect("the game exists");
        game.current_seat = 0;
    }
    probe.held.store(false, Ordering::SeqCst);
    assert!(
        tokio::time::timeout(FINISHES, looping)
            .await
            .expect("the loop should finish")
            .expect("the task should not panic")
    );

    let game = state.read_game(&id).await.expect("the game exists");
    assert!(
        game.moves.iter().any(|record| record.seat_number == 0),
        "seat 0's engine took a turn after the stale answer was dropped"
    );
}
