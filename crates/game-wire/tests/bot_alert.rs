//! What a bot logs when its engine keeps a permit well past its time: in a
//! test binary of its own, as tracing caches which log lines a thread with no
//! subscriber wants, and other tests' threads would be first.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_core::EngineAction;
use game_wire::*;

mod common;
use common::*;

/// Set once the slow engine is asked.
static ASKED: AtomicBool = AtomicBool::new(false);

/// What the test thread logs, for as long as the guard lives. The bot's own
/// task runs on this thread; the engine's blocking thread does not.
fn capture_log() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Arc::new(Mutex::new(Vec::new()));
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || Sink(writer.clone()))
        .finish();
    (log, tracing::subscriber::set_default(subscriber))
}

#[tokio::test]
async fn a_permit_held_well_past_its_time_is_alerted_with_no_further_view() {
    let (log, _guard) = capture_log();
    let engine = TestEngine::new(|_| {
        ASKED.store(true, Ordering::SeqCst);
        // ignores its stop flag
        std::thread::sleep(Duration::from_millis(400));
        EngineAction::Pass
    });
    let h = start_with(vec![], &engine, limit(1, Duration::from_millis(30)));
    h.updates
        .send(update(opening(1, GameStatus::Active)))
        .unwrap();
    // one view only: the alert must come on its own clock. The first view
    // can wait on the dictionary's first load, so time from the search.
    while !ASKED.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let text = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(text.contains("exceeded its move budget"), "{text}");
    assert!(
        text.contains("still holds its search permit well past its time"),
        "{text}"
    );
    drop(h.updates);
    h.bot.await.unwrap();
}
