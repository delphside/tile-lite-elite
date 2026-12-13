//! `Bot<L>` over a link that records what it is sent: the same code the
//! server runs in-process and a harness runs over the wire.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_core::GreedyEngine;
use game_wire::*;
use rules_shared::{BoardState, Rack, VariantRules};
use tokio::sync::mpsc;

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

fn start(answers: Vec<Answer>) -> Harness {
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
    let bot = Bot::new(link, seat, &GreedyEngine::new(), None, None).unwrap();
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
    let refused = Bot::new(link, seat, &GreedyEngine::new(), Some(Level(2)), None);
    assert_eq!(
        refused.err(),
        Some(LevelError::OutOfRange {
            asked: Level(2),
            max: Level(1)
        })
    );
}

#[test]
fn take_turn_does_nothing_off_turn_or_without_its_rack() {
    let mut player = GreedyEngine::new().start(Level(1)).unwrap();
    assert_eq!(
        take_turn(&mut *player, &opening(0, GameStatus::Active), 1, None),
        None
    );
    // seat 0's rack is hidden from this viewer
    assert_eq!(
        take_turn(&mut *player, &opening(0, GameStatus::Active), 0, None),
        None
    );
}
