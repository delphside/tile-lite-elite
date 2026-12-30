//! What the bot's tests share: a scripted link, a game to play and an
//! engine whose player does what each test says.
// Each test binary uses some of these.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use engine_core::{
    EngineAction, EngineMetadata, EnginePlayer, EngineRequest, EngineResponse, GameEngine,
    GreedyEngine,
};
use game_wire::*;
use rules_shared::{BoardState, Rack, VariantRules};
use tokio::sync::{Semaphore, mpsc};

/// One scripted answer to a submission.
pub type Answer = Result<Accepted, SubmitError>;

/// A link fed by the test, which records each submission and answers it
/// from a script.
pub struct ScriptedLink {
    pub updates: mpsc::UnboundedReceiver<GameUpdate>,
    pub sent: Arc<Mutex<Vec<GameMessage>>>,
    /// When each submission arrived.
    pub sent_at: Arc<Mutex<Vec<Instant>>>,
    pub answers: Arc<Mutex<Vec<Answer>>>,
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
        self.sent_at.lock().unwrap().push(Instant::now());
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

pub fn rack_of(word: &str, rules: &VariantRules) -> Rack {
    let mut rack = Rack::default();
    for letter in word.chars() {
        rack.add_letter(rules.alphabet.to_letter(&letter.to_string()).unwrap());
    }
    rack
}

/// A started two-seat game on an empty board. The bot's seat has id 3 and
/// number 1, as after a start that dropped a spent seat.
pub fn opening(on_turn: u8, status: GameStatus) -> GameView {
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

pub struct Harness {
    pub updates: mpsc::UnboundedSender<GameUpdate>,
    pub sent: Arc<Mutex<Vec<GameMessage>>>,
    pub sent_at: Arc<Mutex<Vec<Instant>>>,
    pub bot: tokio::task::JoinHandle<()>,
}

pub fn limit(permits: usize, turn_timeout: Duration) -> SearchLimit {
    SearchLimit {
        permits: Arc::new(Semaphore::new(permits)),
        turn_timeout,
    }
}

pub fn start(answers: Vec<Answer>) -> Harness {
    start_with(
        answers,
        &GreedyEngine::new(),
        limit(1, Duration::from_secs(5)),
    )
}

pub fn start_with(answers: Vec<Answer>, engine: &dyn GameEngine, limit: SearchLimit) -> Harness {
    let (updates, receiver) = mpsc::unbounded_channel();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sent_at = Arc::new(Mutex::new(Vec::new()));
    let link = ScriptedLink {
        updates: receiver,
        sent: sent.clone(),
        sent_at: sent_at.clone(),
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
        sent_at,
        bot: tokio::spawn(bot.run()),
    }
}

pub fn update(view: GameView) -> GameUpdate {
    GameUpdate::Game {
        view,
        because: None,
    }
}

/// An engine whose player does what the test says, so a bot's failures can
/// be made to happen.
pub struct TestEngine {
    play: fn(&EngineRequest<'_>) -> EngineAction,
    metadata: EngineMetadata,
}

impl TestEngine {
    pub fn new(play: fn(&EngineRequest<'_>) -> EngineAction) -> Self {
        Self {
            play,
            metadata: GreedyEngine::new().metadata().clone(),
        }
    }
}

pub struct TestPlayer {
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
