//! Engine searches are bounded by `engine_limit` (D62), and a bot's search
//! holds no lock.
//!
//! Rules: #71's design, *How the engine uses the blocking pool*: every search
//! takes a permit before it starts; the permit moves into the blocking thread
//! and is released only when the engine returns, not when the time runs out;
//! `ENGINE_TURN_TIMEOUT` starts once the permit is held; and no game's lock is
//! held while a search waits for its permit or runs (71-03, *How the version
//! uses Tokio*). A search that runs out of time leaves the seat on turn: the
//! bot makes no move for it (71-06, *A search that fails stays the bot's
//! problem*).
//!
//! The tests seat a probe engine, which records how many searches are inside
//! it at once and can be held until the test lets it go, and start the bot of
//! its seat as the Game service does ([`bots::ensure_bot`]).
use super::tests::{create_test_state, test_database_url};
use super::tests_game_lock::another_game;
use super::*;
use api::GameStatus;
use engine_core::{
    EngineAction, EngineDiagnostics, EngineMetadata, EnginePlayer, EngineRequest, EngineResponse,
    GameEngine, GreedyEngine, Level, LevelError,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Generous for a slow CI runner: every wait polls for an event, so a fast
/// machine never waits this long.
const FINISHES: Duration = Duration::from_secs(60);
const STILL_WAITING: Duration = Duration::from_millis(300);

struct ProbeEngine {
    me: std::sync::Weak<ProbeEngine>,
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
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            metadata,
            inside: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            search_time,
            held: AtomicBool::new(held),
        })
    }
}

impl ProbeEngine {
    fn probe(&self) -> Arc<ProbeEngine> {
        self.me.upgrade().expect("the probe is alive")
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

    fn start(&self, _level: Level) -> Result<Box<dyn EnginePlayer>, LevelError> {
        Ok(Box::new(ProbePlayer(self.probe())))
    }
}

/// The probe, as a bot plays it.
struct ProbePlayer(Arc<ProbeEngine>);

impl EnginePlayer for ProbePlayer {
    fn choose_action(&mut self, request: EngineRequest<'_>) -> EngineResponse {
        self.0.choose_action(request)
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

/// A state whose engine registry holds the probe, whose limit is `permits` and
/// whose searches get `turn_timeout`.
async fn state_with(probe: &Arc<ProbeEngine>, permits: usize, turn_timeout: Duration) -> AppState {
    let mut state = create_test_state(&test_database_url()).await;
    state.engines.engines.push(probe.clone());
    // The probe is a bot the server runs, under an account of its own.
    state.bot_list = Arc::new(
        BotList::resolve(None, &state.db, &state.engines)
            .await
            .expect("the bots resolve"),
    );
    state.engine_limit = Arc::new(Semaphore::new(permits));
    state.engine_turn_timeout = turn_timeout;
    state
}

/// A new game with the probe in its engine seat, put on turn as it is when a
/// human's move has just passed the turn to it. Its bot is not started.
async fn game_with_probe_on_turn(state: &AppState, creator: &str) -> String {
    let (created, _) = another_game(build_router(state.clone()), creator).await;
    let mut game = state.lock_game(&created.id).await.expect("the game exists");
    game.put_in_play();
    game.current_seat = 1;
    game.seats_mut()[1].engine_id = Some("probe".to_string());
    game.seats_mut()[1].player = Some(
        state
            .bot_list
            .named("probe")
            .expect("the probe is listed")
            .account
            .clone(),
    );
    created.id
}

/// Writes the game as it now is, so a reload after a failed save finds it in
/// play with the probe in its seat.
async fn save_as_it_is(state: &AppState, game_id: &str) {
    let game = state.lock_game(game_id).await.expect("the game exists");
    let mut saved = GameSession::clone(&game);
    saved.set_unsaved(false);
    persistence::save_game_logged(&state.db, &saved, None)
        .await
        .expect("saved");
}

/// Starts the bot of the game's seat `number`, as the Game service does after
/// the change that put it on turn.
async fn start_bot(state: &AppState, game_id: &str, number: u8) {
    let seat = {
        let game = state.read_game(game_id).await.expect("the game exists");
        game.seats()
            .iter()
            .find(|seat| seat.number == number)
            .expect("the seat exists")
            .id
    };
    bots::ensure_bot(state, game_id, seat);
}

async fn moves_of(state: &AppState, game_id: &str) -> usize {
    state
        .read_game(game_id)
        .await
        .expect("the game exists")
        .moves
        .len()
}

/// Waits until `condition` holds, or fails the test.
async fn until(what: &str, mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(FINISHES, async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

async fn probe_is_searching(probe: &Arc<ProbeEngine>) {
    until("the probe is searching", async || {
        probe.inside.load(Ordering::SeqCst) >= 1
    })
    .await;
}

#[tokio::test]
async fn with_one_permit_two_games_do_not_search_at_once() {
    let probe = ProbeEngine::new(Duration::from_millis(150), false);
    let state = state_with(&probe, 1, FINISHES).await;
    let one = game_with_probe_on_turn(&state, "Gwen").await;
    let two = game_with_probe_on_turn(&state, "Hugo").await;

    start_bot(&state, &one, 1).await;
    start_bot(&state, &two, 1).await;
    until("both bots have moved", async || {
        moves_of(&state, &one).await >= 1 && moves_of(&state, &two).await >= 1
    })
    .await;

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
    let state = state_with(&probe, 1, Duration::from_millis(100)).await;
    let one = game_with_probe_on_turn(&state, "Iris").await;
    let two = game_with_probe_on_turn(&state, "Jude").await;

    // The first search runs out of time. The bot makes no move for it: the seat
    // stays on turn, for the move time limit to retire.
    start_bot(&state, &one, 1).await;
    probe_is_searching(&probe).await;
    tokio::time::sleep(Duration::from_millis(100) + STILL_WAITING).await;
    assert_eq!(
        moves_of(&state, &one).await,
        0,
        "no move for a search past its time"
    );
    assert_eq!(
        state.engine_limit.available_permits(),
        0,
        "the engine is still running, so its permit is still held"
    );

    // So a second search waits, and its own time has not started.
    start_bot(&state, &two, 1).await;
    tokio::time::sleep(STILL_WAITING).await;
    assert_eq!(
        moves_of(&state, &two).await,
        0,
        "the second search waits for a permit"
    );
    assert_eq!(probe.peak.load(Ordering::SeqCst), 1);

    // The engine returns: the permit is released and the second search runs.
    probe.held.store(false, Ordering::SeqCst);
    until("the second bot has moved", async || {
        moves_of(&state, &two).await >= 1
    })
    .await;
    until("the permit is back", async || {
        state.engine_limit.available_permits() >= 1
    })
    .await;
    assert_eq!(
        moves_of(&state, &one).await,
        0,
        "the answer that came after its time was not played"
    );
}

/// R6-1. A game queued for a permit, and one whose engine is searching, hold
/// no lock: reads of either, a listing over every game and the overdue-turn
/// sweep all finish while the only permit is taken.
#[tokio::test]
async fn a_game_queued_for_a_permit_blocks_no_reader_listing_or_sweep() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, FINISHES).await;
    let a = game_with_probe_on_turn(&state, "Kit").await;
    let b = game_with_probe_on_turn(&state, "Lena").await;

    // A's engine takes the permit and does not return; B queues behind it.
    start_bot(&state, &a, 1).await;
    probe_is_searching(&probe).await;
    start_bot(&state, &b, 1).await;
    tokio::time::sleep(STILL_WAITING).await;
    assert_eq!(moves_of(&state, &b).await, 0, "B waits for the permit");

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
            if game_service::read_handle_for_test(handle).await.is_some() {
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
    until("both bots have moved", async || {
        moves_of(&state, &a).await >= 1 && moves_of(&state, &b).await >= 1
    })
    .await;
}

/// R6-2. A search's time starts when it holds the permit, not when it joins
/// the queue: one that queued for longer than its whole budget still gets the
/// engine's own answer, and is not given up on.
#[tokio::test]
async fn the_time_limit_starts_only_once_the_permit_is_held() {
    // A search takes 40 ms of its own, which a limit counted from the queue
    // would cut short: its time would be spent before it began.
    let search_time = Duration::from_millis(40);
    let budget = Duration::from_millis(150);
    let probe = ProbeEngine::new(search_time, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, budget).await;
    let one = game_with_probe_on_turn(&state, "Mona").await;
    let two = game_with_probe_on_turn(&state, "Nils").await;

    // One's search overruns and keeps the permit while its engine is held.
    start_bot(&state, &one, 1).await;
    probe_is_searching(&probe).await;
    start_bot(&state, &two, 1).await;
    tokio::time::sleep(budget * 3).await;
    assert_eq!(
        moves_of(&state, &two).await,
        0,
        "two is still queued, past its budget"
    );

    probe.held.store(false, Ordering::SeqCst);
    until("two has moved", async || moves_of(&state, &two).await >= 1).await;

    let game = state.read_game(&two).await.expect("the game exists");
    let elapsed_us = game
        .moves
        .last()
        .and_then(|record| record.elapsed_us)
        .expect("the move recorded how long the bot took");
    assert!(
        elapsed_us >= search_time.as_micros() as u64,
        "the search ran to its end ({elapsed_us} us)"
    );
}

/// R7-1. An answer for a position that moved on while the engine searched is
/// refused by `apply`, and nothing is recorded.
#[tokio::test]
async fn an_answer_for_a_position_that_moved_on_is_dropped() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, FINISHES).await;
    let id = game_with_probe_on_turn(&state, "Olga").await;

    start_bot(&state, &id, 1).await;
    probe_is_searching(&probe).await;

    // Meanwhile the engine's seat is force-resigned, through the Game service
    // so the bot is told: the game is over.
    game_service::submit(
        &state,
        &id,
        game_service::Submission::new(GameCommand::sent_by(
            crate::game_state::anyone(),
            GameMessage::ForceResign { seat: 1 },
        )),
    )
    .await
    .unwrap_or_else(|_| panic!("the creator's override resigns the engine's seat"));
    let (moves, version) = {
        let game = state.read_game(&id).await.expect("the game exists");
        assert_eq!(game.status, GameStatus::Finished);
        (game.moves.len(), game.version())
    };

    probe.held.store(false, Ordering::SeqCst);
    until("the search has returned", async || {
        state.engine_limit.available_permits() >= 1
    })
    .await;
    // The bot submits as the search returns and ends with the game, so its
    // place being free means its stale answer has been dealt with.
    let seat = state.read_game(&id).await.expect("the game exists").seats()[1].id;
    until("the bot has ended", async || {
        !state.bots.is_running(&id, seat)
    })
    .await;

    let game = state.read_game(&id).await.expect("the game exists");
    assert_eq!(game.moves.len(), moves, "no move was recorded");
    assert_eq!(game.version(), version, "the version did not move");
}

/// What an answer for an earlier turn of the same seat comes to: `apply` is a
/// function of the game and the message, which names a seat and no turn, so an
/// answer is judged against the position as it now stands. A pass is legal
/// whenever the seat is on turn, so it is applied.
#[tokio::test]
async fn an_answer_for_an_earlier_turn_of_the_same_seat_is_judged_by_the_game_now() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, FINISHES).await;
    let id = game_with_probe_on_turn(&state, "Quin").await;

    start_bot(&state, &id, 1).await;
    probe_is_searching(&probe).await;

    // Meanwhile two turns pass and the same engine seat is on turn again.
    let moves = {
        let mut game = state.lock_game(&id).await.expect("the game exists");
        game.advance_turns_for_test(2);
        game.moves.len()
    };

    probe.held.store(false, Ordering::SeqCst);
    until("the answer is played", async || {
        moves_of(&state, &id).await > moves
    })
    .await;
    let game = state.read_game(&id).await.expect("the game exists");
    assert_eq!(game.moves.last().map(|m| m.seat_number), Some(1));
}

/// R7-4. A bot whose answer is stale does not hold up the others: the turn
/// passed to another engine seat, whose own bot plays it.
#[tokio::test]
async fn a_stale_answer_does_not_stop_the_other_bot() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, FINISHES).await;
    let id = game_with_probe_on_turn(&state, "Pia").await;
    {
        // Seat 0 is an engine too, so the turn can pass to it.
        let mut game = state.lock_game(&id).await.expect("the game exists");
        let seat = &mut game.seats_mut()[0];
        seat.kind = api::SeatKind::Engine;
        seat.engine_id = Some("greedy-v1".to_string());
        seat.player = Some(
            state
                .bot_list
                .named("greedy-v1")
                .expect("greedy is listed")
                .account
                .clone(),
        );
    }
    start_bot(&state, &id, 1).await;
    probe_is_searching(&probe).await;

    // The turn passes to seat 0 while the probe searches, and seat 0's bot
    // starts. The probe holds the only permit, so it is let go once the turn
    // has passed: its answer is stale, and seat 0's bot must still move.
    {
        let mut game = state.lock_game(&id).await.expect("the game exists");
        game.current_seat = 0;
    }
    start_bot(&state, &id, 0).await;
    probe.held.store(false, Ordering::SeqCst);

    until("seat 0's bot has played", async || {
        let game = state.read_game(&id).await.expect("the game exists");
        game.moves.iter().any(|record| record.seat_number == 0)
    })
    .await;
}

/// G6: a bot's move whose save fails is sent once more after `Retry-After`,
/// and applied if that save succeeds.
#[tokio::test]
async fn a_bots_move_whose_save_failed_is_sent_again_and_applied_when_that_save_succeeds() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, FINISHES).await;
    let game_id = game_with_probe_on_turn(&state, "Hera").await;
    save_as_it_is(&state, &game_id).await;
    start_bot(&state, &game_id, 1).await;
    probe_is_searching(&probe).await;
    let before = moves_of(&state, &game_id).await;

    // The bot's save fails, once; the engine then answers.
    super::tests_game_service::fail_next_saves(&state, [super::tests_game_service::broken()]);
    probe.held.store(false, Ordering::SeqCst);
    until("the failed save is used up", async || {
        state.save_failures.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        moves_of(&state, &game_id).await,
        before,
        "the failed save changed nothing"
    );

    // The second send, after the 2 seconds the 503 asked for, lands.
    until("the second send is applied", async || {
        moves_of(&state, &game_id).await == before + 1
    })
    .await;
}

/// G6: a second failure leaves the seat on turn, with no third send.
#[tokio::test]
async fn a_bots_move_whose_second_save_fails_too_is_not_sent_a_third_time() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, FINISHES).await;
    let game_id = game_with_probe_on_turn(&state, "Iris").await;
    save_as_it_is(&state, &game_id).await;
    start_bot(&state, &game_id, 1).await;
    probe_is_searching(&probe).await;
    let before = moves_of(&state, &game_id).await;

    super::tests_game_service::fail_next_saves(
        &state,
        [
            super::tests_game_service::broken(),
            super::tests_game_service::broken(),
        ],
    );
    probe.held.store(false, Ordering::SeqCst);
    until("both sends have failed", async || {
        state.save_failures.lock().unwrap().is_empty()
    })
    .await;
    // Far longer than the retry wait, and nothing more is sent: the seat is
    // still on turn and no move was made.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let game = state.read_game(&game_id).await.expect("the game exists");
    assert_eq!(game.moves.len(), before);
    assert_eq!(game.current_seat, 1, "the seat stays on turn");
}

// ---- the sweep of WP A's acceptance: a search that fails, and a game that moved on ----

/// How a scripted search goes wrong.
#[derive(Clone, Copy, Debug)]
enum Failure {
    /// The search panics.
    Panic,
    /// The search answers with a move the game refuses: an exchange of tiles
    /// nobody holds.
    Illegal,
    /// The search runs until its time is up and told to stop.
    Overrun,
}

/// An engine that fails as its script says, once for each entry, and passes
/// when the script is empty. Registered as `probe`, so a game's seat takes it as
/// it takes the probe.
struct ScriptedEngine {
    me: std::sync::Weak<ScriptedEngine>,
    metadata: EngineMetadata,
    script: std::sync::Mutex<std::collections::VecDeque<Failure>>,
    asked: AtomicUsize,
}

impl ScriptedEngine {
    fn new(script: &[Failure]) -> Arc<Self> {
        let mut metadata = GreedyEngine::new().metadata().clone();
        metadata.id = "probe".to_string();
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            metadata,
            script: std::sync::Mutex::new(script.iter().copied().collect()),
            asked: AtomicUsize::new(0),
        })
    }

    fn respond(&self, request: EngineRequest<'_>) -> EngineResponse {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let failure = self.script.lock().unwrap().pop_front();
        let action = match failure {
            Some(Failure::Panic) => panic!("the scripted engine panics"),
            Some(Failure::Illegal) => EngineAction::Exchange(vec![
                rules_shared::Tile::Letter(
                    rules_shared::Letter::from('Q')
                );
                8
            ]),
            Some(Failure::Overrun) => {
                while !request.stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                EngineAction::Pass
            }
            None => EngineAction::Pass,
        };
        EngineResponse {
            action,
            diagnostics: EngineDiagnostics::default(),
        }
    }
}

impl GameEngine for ScriptedEngine {
    fn metadata(&self) -> &EngineMetadata {
        &self.metadata
    }

    fn choose_action(&self, request: EngineRequest<'_>) -> EngineResponse {
        self.respond(request)
    }

    fn max_level(&self) -> Level {
        Level(1)
    }

    fn default_level(&self) -> Level {
        Level(1)
    }

    fn start(&self, _level: Level) -> Result<Box<dyn EnginePlayer>, LevelError> {
        Ok(Box::new(ScriptedPlayer(
            self.me.upgrade().expect("the engine is alive"),
        )))
    }
}

struct ScriptedPlayer(Arc<ScriptedEngine>);

impl EnginePlayer for ScriptedPlayer {
    fn choose_action(&mut self, request: EngineRequest<'_>) -> EngineResponse {
        self.0.respond(request)
    }
}

/// Box 58 (supersedes #582 *#71 WP G: Test for the engine move timeout*): an
/// engine search that returns an error (here, a move the game refuses), panics
/// or runs past `ENGINE_TURN_TIMEOUT` leaves its seat on turn and the game
/// playable, nothing is returned to the human whose move started it, and a later
/// legal move applies.
#[tokio::test]
async fn a_search_that_errors_panics_or_overruns_leaves_the_seat_on_turn_and_a_later_move_applies()
{
    for failure in [Failure::Illegal, Failure::Panic, Failure::Overrun] {
        let engine = ScriptedEngine::new(&[failure]);
        let mut state = create_test_state(&test_database_url()).await;
        state.engines.engines.push(engine.clone());
        state.bot_list = Arc::new(
            BotList::resolve(None, &state.db, &state.engines)
                .await
                .expect("the bots resolve"),
        );
        state.engine_turn_timeout = Duration::from_millis(150);
        let (created, token) = another_game(build_router(state.clone()), "Mona").await;
        let id = created.id;
        {
            // Under way, the person on turn, the scripted engine in the other seat.
            let mut game = state.lock_game(&id).await.expect("the game exists");
            game.put_in_play();
            game.current_seat = 0;
            game.seats_mut()[1].engine_id = Some("probe".to_string());
            game.seats_mut()[1].player = Some(
                state
                    .bot_list
                    .named("probe")
                    .expect("the engine is listed")
                    .account
                    .clone(),
            );
        }
        save_as_it_is(&state, &id).await;
        start_bot(&state, &id, 1).await;

        // The person passes: the engine is on turn, and fails.
        let answer =
            super::tests_send::send_pass(build_router(state.clone()), &token, &id, 0).await;
        assert_eq!(
            answer.status(),
            StatusCode::OK,
            "{failure:?}: the person is answered as for any pass"
        );
        super::tests_send::accepted(answer).await;
        until("the engine has been asked", async || {
            engine.asked.load(Ordering::SeqCst) >= 1
        })
        .await;
        // Long enough for a refusal, a panic or the time-out to have happened.
        tokio::time::sleep(Duration::from_millis(600)).await;
        {
            let game = state.read_game(&id).await.expect("the game exists");
            assert_eq!(game.status, GameStatus::Active, "{failure:?}");
            assert_eq!(game.current_seat, 1, "{failure:?}: the seat stays on turn");
            assert_eq!(game.moves.len(), 1, "{failure:?}: only the person's pass");
        }

        // The game goes on: a change the bot is told of puts the seat before it
        // again, and now the engine passes and the move applies.
        super::tests_send::accepted(
            super::tests_send::send_chat(build_router(state.clone()), &token, &id, "still there?")
                .await,
        )
        .await;
        until("the seat's later move applies", async || {
            moves_of(&state, &id).await == 2
        })
        .await;
        let game = state.read_game(&id).await.expect("the game exists");
        assert_eq!(game.moves[1].seat_number, 1, "{failure:?}");
        assert_eq!(
            game.current_seat, 0,
            "{failure:?}: it is the person's again"
        );
    }
}

/// Box 59: a bot move whose game was aborted during its search is refused on
/// arrival and changes nothing. (One whose seat was retired is
/// `an_answer_for_a_position_that_moved_on_is_dropped`.)
#[tokio::test]
async fn an_answer_for_a_game_aborted_during_its_search_is_refused_and_changes_nothing() {
    let probe = ProbeEngine::new(Duration::ZERO, true);
    let _release = ReleaseOnDrop(probe.clone());
    let state = state_with(&probe, 1, FINISHES).await;
    let id = game_with_probe_on_turn(&state, "Nell").await;

    start_bot(&state, &id, 1).await;
    probe_is_searching(&probe).await;
    game_service::submit(
        &state,
        &id,
        game_service::Submission::new(GameCommand::sent_by(
            crate::game_state::anyone(),
            GameMessage::Abort,
        )),
    )
    .await
    .unwrap_or_else(|_| panic!("the creator aborts"));
    let (moves, version) = {
        let game = state.read_game(&id).await.expect("the game exists");
        assert_eq!(game.status, GameStatus::Aborted);
        (game.moves.len(), game.version())
    };

    probe.held.store(false, Ordering::SeqCst);
    until("the search has returned", async || {
        state.engine_limit.available_permits() >= 1
    })
    .await;
    let seat = state.read_game(&id).await.expect("the game exists").seats()[1].id;
    until("the bot has ended", async || {
        !state.bots.is_running(&id, seat)
    })
    .await;
    let game = state.read_game(&id).await.expect("the game exists");
    assert_eq!(game.status, GameStatus::Aborted);
    assert_eq!(game.moves.len(), moves, "no move was recorded");
    assert_eq!(game.version(), version, "the version did not move");
}
