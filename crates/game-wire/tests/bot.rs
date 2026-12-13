//! `Bot<L>` over a link that records what it is sent: the same code the
//! server runs in-process and a harness runs over the wire.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_core::{
    EngineAction, EngineMetadata, EnginePlayer, EngineRequest, EngineResponse, GameEngine,
    GreedyEngine,
};
use game_wire::*;
use rules_shared::{BoardState, Rack, VariantRules};
use tokio::sync::{Semaphore, mpsc};

/// One scripted answer to a submission.
type Answer = Result<Accepted, SubmitError>;

/// A link fed by the test, which records each submission and answers it
/// from a script.
struct ScriptedLink {
    updates: mpsc::UnboundedReceiver<GameUpdate>,
    sent: Arc<Mutex<Vec<GameMessage>>>,
    answers: Arc<Mutex<Vec<Answer>>>,
}

impl GameLink for ScriptedLink {
    async fn on_event(&mut self) -> Result<GameUpdate, LinkError> {
        self.updates.recv().await.ok_or(LinkError::Closed)
    }

    async fn submit(
        &self,
        _game_id: GameId,
        message: GameMessage,
    ) -> Result<Accepted, SubmitError> {
        self.sent.lock().unwrap().push(message);
        let mut answers = self.answers.lock().unwrap();
        if answers.is_empty() {
            Ok(Accepted {
                view: opening(0, GameStatus::Active),
                reason: None,
            })
        } else {
            answers.remove(0)
        }
    }
}

fn rack_of(word: &str, rules: &VariantRules) -> Rack {
    let mut rack = Rack::default();
    for letter in word.chars() {
        rack.add_letter(rules.alphabet.to_letter(&letter.to_string()).unwrap());
    }
    rack
}

/// A started two-seat game on an empty board. The bot's seat has id 3 and
/// number 1, as after a start that dropped a spent seat.
fn opening(on_turn: u8, status: GameStatus) -> GameView {
    let variant = Variant::new("official").unwrap();
    let rules = variant.rules();
    let seat = |id, number, rack| SeatView {
        id: SeatId(id),
        number,
        player: Some(PlayerId(format!("p{id}"))),
        state: SeatState::Playing { rack, score: 0 },
    };
    GameView {
        game_id: GameId("g1".into()),
        version: 2,
        turn: 1,
        status,
        creator: PlayerId("p1".into()),
        language: "sowpods".into(),
        board_layout: "standard".into(),
        current_seat: on_turn,
        winner_seat: None,
        final_bonus: None,
        bag_count: 86,
        move_time_limit_seconds: 3600,
        turn_started_at: 0,
        seats: vec![
            seat(1, 0, SeatRack::Hidden(7)),
            seat(3, 1, SeatRack::Visible(rack_of("CATSDOG", &rules))),
        ],
        board: BoardState::new(&rules),
        variant,
        moves: vec![],
        messages: vec![],
        players: vec![],
    }
}

struct Harness {
    updates: mpsc::UnboundedSender<GameUpdate>,
    sent: Arc<Mutex<Vec<GameMessage>>>,
    bot: tokio::task::JoinHandle<()>,
}

fn limit(permits: usize, turn_timeout: Duration) -> SearchLimit {
    SearchLimit {
        permits: Arc::new(Semaphore::new(permits)),
        turn_timeout,
    }
}

fn start(answers: Vec<Answer>) -> Harness {
    start_with(
        answers,
        &GreedyEngine::new(),
        limit(1, Duration::from_secs(5)),
    )
}

fn start_with(answers: Vec<Answer>, engine: &dyn GameEngine, limit: SearchLimit) -> Harness {
    let (updates, receiver) = mpsc::unbounded_channel();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let link = ScriptedLink {
        updates: receiver,
        sent: sent.clone(),
        answers: Arc::new(Mutex::new(answers)),
    };
    let seat = SeatRef {
        game_id: GameId("g1".into()),
        seat: SeatId(3),
    };
    let bot = Bot::new(link, seat, engine, None, limit).unwrap();
    Harness {
        updates,
        sent,
        bot: tokio::spawn(bot.run()),
    }
}

fn update(view: GameView) -> GameUpdate {
    GameUpdate::Game {
        view,
        because: None,
    }
}

#[tokio::test]
async fn a_bot_plays_its_own_seat_by_number_on_its_turn_and_ends_with_the_game() {
    let h = start(vec![]);
    h.updates
        .send(update(opening(0, GameStatus::Active)))
        .unwrap();
    h.updates
        .send(update(opening(1, GameStatus::Active)))
        .unwrap();
    h.updates
        .send(update(opening(0, GameStatus::Finished)))
        .unwrap();
    h.bot.await.unwrap();

    let sent = h.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one turn, one message: {sent:?}");
    assert!(
        matches!(sent[0], GameMessage::Place { seat: 1, .. }),
        "the bot places for seat number 1, its id being 3: {sent:?}"
    );
}

#[tokio::test]
async fn a_failed_save_is_sent_once_more_and_then_left_to_the_time_limit() {
    let busy = || -> Answer {
        Err(SubmitError::NotSaved {
            retry_after: Duration::from_millis(1),
        })
    };
    let h = start(vec![busy(), busy(), busy()]);
    h.updates
        .send(update(opening(1, GameStatus::Active)))
        .unwrap();
    h.updates
        .send(GameUpdate::GameRemoved(GameId("g1".into())))
        .unwrap();
    h.bot.await.unwrap();

    let sent = h.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "the move and one retry: {sent:?}");
    assert_eq!(sent[0], sent[1], "the retry is the same move");
}

#[tokio::test]
async fn a_bot_ends_when_its_link_closes() {
    let h = start(vec![]);
    drop(h.updates);
    h.bot.await.unwrap();
    assert!(h.sent.lock().unwrap().is_empty());
}

#[test]
fn a_level_the_engine_does_not_have_is_refused_when_the_bot_is_made() {
    let (_updates, receiver) = mpsc::unbounded_channel();
    let link = ScriptedLink {
        updates: receiver,
        sent: Arc::default(),
        answers: Arc::default(),
    };
    let seat = SeatRef {
        game_id: GameId("g1".into()),
        seat: SeatId(3),
    };
    let refused = Bot::new(
        link,
        seat,
        &GreedyEngine::new(),
        Some(Level(2)),
        limit(1, Duration::from_secs(5)),
    );
    assert_eq!(
        refused.err(),
        Some(LevelError::OutOfRange {
            asked: Level(2),
            max: Level(1)
        })
    );
    // level 0 is below every engine's range
    assert_eq!(
        GreedyEngine::new().start(Level(0)).err(),
        Some(LevelError::OutOfRange {
            asked: Level(0),
            max: Level(1)
        })
    );
}

#[test]
fn take_turn_does_nothing_off_turn_or_without_its_rack() {
    let mut player = GreedyEngine::new().start(Level(1)).unwrap();
    let never = AtomicBool::new(false);
    assert_eq!(
        take_turn(
            &mut *player,
            &opening(0, GameStatus::Active),
            1,
            None,
            &never
        ),
        None
    );
    // seat 0's rack is hidden from this viewer
    assert_eq!(
        take_turn(
            &mut *player,
            &opening(0, GameStatus::Active),
            0,
            None,
            &never
        ),
        None
    );
}

/// An engine whose player does what the test says, so a bot's failures can
/// be made to happen.
struct TestEngine {
    play: fn(&EngineRequest<'_>) -> EngineAction,
    metadata: EngineMetadata,
}

impl TestEngine {
    fn new(play: fn(&EngineRequest<'_>) -> EngineAction) -> Self {
        Self {
            play,
            metadata: GreedyEngine::new().metadata().clone(),
        }
    }
}

struct TestPlayer {
    play: fn(&EngineRequest<'_>) -> EngineAction,
}

impl EnginePlayer for TestPlayer {
    fn choose_action(&mut self, request: EngineRequest<'_>) -> EngineResponse {
        EngineResponse {
            action: (self.play)(&request),
            diagnostics: Default::default(),
        }
    }
}

impl GameEngine for TestEngine {
    fn metadata(&self) -> &EngineMetadata {
        &self.metadata
    }
    fn max_level(&self) -> Level {
        Level(1)
    }
    fn default_level(&self) -> Level {
        Level(1)
    }
    fn start(&self, _level: Level) -> Result<Box<dyn EnginePlayer>, LevelError> {
        Ok(Box::new(TestPlayer { play: self.play }))
    }
    fn choose_action(&self, request: EngineRequest<'_>) -> EngineResponse {
        EngineResponse {
            action: (self.play)(&request),
            diagnostics: Default::default(),
        }
    }
}

#[tokio::test]
async fn a_panicking_engine_leaves_the_seat_on_turn_and_the_bot_running() {
    let engine = TestEngine::new(|_| panic!("the test engine panics"));
    let h = start_with(vec![], &engine, limit(1, Duration::from_secs(5)));
    // twice: the second search finds the lock the first poisoned
    for _ in 0..2 {
        h.updates
            .send(update(opening(1, GameStatus::Active)))
            .unwrap();
    }
    h.updates
        .send(GameUpdate::GameRemoved(GameId("g1".into())))
        .unwrap();
    h.bot.await.expect("the bot itself does not panic");
    assert!(h.sent.lock().unwrap().is_empty(), "nothing is sent");
}

/// Set by the slow engine once it sees its stop flag.
static STOPPED: AtomicBool = AtomicBool::new(false);

#[tokio::test]
async fn a_search_past_its_time_is_asked_to_stop_and_sends_nothing() {
    let engine = TestEngine::new(|request| {
        while !request.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        STOPPED.store(true, Ordering::Relaxed);
        EngineAction::Pass
    });
    let limit = limit(1, Duration::from_millis(20));
    let permits = limit.permits.clone();
    let h = start_with(vec![], &engine, limit);
    h.updates
        .send(update(opening(1, GameStatus::Active)))
        .unwrap();
    h.updates
        .send(GameUpdate::GameRemoved(GameId("g1".into())))
        .unwrap();
    h.bot.await.unwrap();
    // the permit comes back once the engine has seen the flag and returned
    let _permit = tokio::time::timeout(Duration::from_secs(5), permits.acquire())
        .await
        .expect("the permit is returned")
        .unwrap();
    assert!(
        STOPPED.load(Ordering::Relaxed),
        "the engine saw its stop flag"
    );
    assert!(
        h.sent.lock().unwrap().is_empty(),
        "the late pass is not sent"
    );
}

/// The permits left while the counting engine searched.
static LEFT: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// The counting engine's semaphore, for it to read while it searches.
static PERMITS: Mutex<Option<Arc<Semaphore>>> = Mutex::new(None);

#[tokio::test]
async fn a_search_holds_a_permit_while_it_runs() {
    let engine = TestEngine::new(|_| {
        let permits = PERMITS.lock().unwrap().clone().unwrap();
        LEFT.lock().unwrap().push(permits.available_permits());
        EngineAction::Pass
    });
    let limit = limit(2, Duration::from_secs(5));
    *PERMITS.lock().unwrap() = Some(limit.permits.clone());
    let h = start_with(vec![], &engine, limit);
    h.updates
        .send(update(opening(1, GameStatus::Active)))
        .unwrap();
    h.updates
        .send(GameUpdate::GameRemoved(GameId("g1".into())))
        .unwrap();
    h.bot.await.unwrap();
    assert_eq!(*LEFT.lock().unwrap(), vec![1], "one of two permits in use");
    assert_eq!(
        *h.sent.lock().unwrap(),
        vec![GameMessage::Pass { seat: 1 }],
        "the search's answer is sent"
    );
}

#[tokio::test]
async fn an_engine_that_ignores_stop_holds_one_permit_however_many_views_come() {
    let engine = TestEngine::new(|_| {
        // ignores its stop flag
        std::thread::sleep(Duration::from_millis(600));
        EngineAction::Pass
    });
    let limit = limit(3, Duration::from_millis(30));
    let permits = limit.permits.clone();
    let h = start_with(vec![], &engine, limit);
    for _ in 0..3 {
        h.updates
            .send(update(opening(1, GameStatus::Active)))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert_eq!(
        permits.available_permits(),
        2,
        "one permit, not one per view"
    );
    h.updates
        .send(GameUpdate::GameRemoved(GameId("g1".into())))
        .unwrap();
    h.bot.await.unwrap();
    let _all = tokio::time::timeout(Duration::from_secs(5), permits.acquire_many(3))
        .await
        .expect("the permit comes back once the engine returns")
        .unwrap();
    assert!(
        h.sent.lock().unwrap().is_empty(),
        "the late pass is not sent"
    );
}
