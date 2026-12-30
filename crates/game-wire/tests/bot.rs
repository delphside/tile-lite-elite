//! `Bot<L>` over a link that records what it is sent: the same code the
//! server runs in-process and a harness runs over the wire.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_core::{EngineAction, GameEngine, GreedyEngine};
use game_wire::*;
use tokio::sync::{Semaphore, mpsc};

mod common;
use common::*;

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

/// G6: the retry waits as long as the refusal asks.
#[tokio::test]
async fn a_failed_save_is_sent_once_more_and_then_left_to_the_time_limit() {
    let retry_after = Duration::from_millis(50);
    let busy = || -> Answer { Err(SubmitError::NotSaved { retry_after }) };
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
    let sent_at = h.sent_at.lock().unwrap().clone();
    let waited = sent_at[1].duration_since(sent_at[0]);
    assert!(waited >= retry_after, "the retry came after {waited:?}");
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
        sent_at: Arc::default(),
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

static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[tokio::test]
async fn a_bot_searches_again_once_its_overrun_search_returns() {
    let engine = TestEngine::new(|_| {
        if ASKED.fetch_add(1, Ordering::SeqCst) == 0 {
            // the first search ignores its stop flag and overruns
            std::thread::sleep(Duration::from_millis(150));
        }
        EngineAction::Pass
    });
    let h = start_with(vec![], &engine, limit(1, Duration::from_millis(30)));
    h.updates
        .send(update(opening(1, GameStatus::Active)))
        .unwrap();
    // the first view can wait on the dictionary's first load; time from the
    // search's start
    while ASKED.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
    h.updates
        .send(update(opening(1, GameStatus::Active)))
        .unwrap();
    h.updates
        .send(GameUpdate::GameRemoved(GameId("g1".into())))
        .unwrap();
    h.bot.await.unwrap();
    assert_eq!(
        ASKED.load(Ordering::SeqCst),
        2,
        "asked again after it returned"
    );
    assert_eq!(
        *h.sent.lock().unwrap(),
        vec![GameMessage::Pass { seat: 1 }],
        "only the second, timely answer is sent"
    );
}
