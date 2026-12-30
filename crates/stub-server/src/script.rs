//! What a test writes: a game in the words of a test, made into the
//! `GameView` one viewer would be sent.
//!
//! The board and the scores are worked out from the moves, so a script cannot
//! send a state whose parts disagree, and every state goes through
//! `game_wire`'s own conversions, so the contract is the real one.

use game_wire::{
    ChatContent, ChatMessage, Departure, FinalBonus, GameId, GameStatus, GameView, Invitation,
    MoveKind, MoveRecord, PlayerId, PlayerRef, SeatId, SeatRack, SeatState, SeatView, Variant,
};
use rules_shared::{BoardCell, BoardState, FilledCell, Letter, Position, Rack, VariantRules};
use serde::Deserialize;
use std::collections::BTreeMap;

impl Game {
    /// How many seats somebody holds, and how many there are, less the spent
    /// ones.
    pub fn seats_filled_and_total(&self) -> (u8, u8) {
        let count = |states: &[State]| {
            let of = |seat: &&Seat| states.contains(&seat.state);
            u8::try_from(self.seats.iter().filter(of).count()).unwrap_or(u8::MAX)
        };
        let filled = count(&[State::Claimed, State::Playing, State::Departed]);
        let waiting = count(&[State::ByName, State::ByEmail, State::Open]);
        (filled, filled + waiting)
    }
}

fn official() -> String {
    "official".to_string()
}

fn one() -> i64 {
    1
}

fn three_days() -> u64 {
    3 * 86_400
}

fn bag() -> u16 {
    50
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Waiting,
    Active,
    Finished,
    Aborted,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Game {
    pub id: String,
    #[serde(default = "official")]
    pub variant: String,
    pub status: Status,
    #[serde(default = "one")]
    pub version: i64,
    pub creator: String,
    #[serde(default)]
    pub current_seat: u8,
    #[serde(default)]
    pub winner_seat: Option<u8>,
    /// The seat that went out, and what it was given for it.
    #[serde(default)]
    pub final_bonus: Option<(u8, i32)>,
    #[serde(default = "bag")]
    pub bag: u16,
    #[serde(default = "three_days")]
    pub move_time_limit_seconds: u64,
    pub seats: Vec<Seat>,
    #[serde(default)]
    pub moves: Vec<Move>,
    #[serde(default)]
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    ByName,
    ByEmail,
    Open,
    Claimed,
    Declined,
    Withdrawn,
    Playing,
    Departed,
}

/// One seat. Its number is its place in the list.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seat {
    pub id: u32,
    pub state: State,
    /// Who holds it, or whom its invitation names.
    #[serde(default)]
    pub player: Option<String>,
    /// The address an invitation went to, which only the creator is sent.
    #[serde(default)]
    pub address: Option<String>,
    /// Its tiles, a letter each and `?` for a blank. Only its holder is sent
    /// them; everybody is sent how many there are.
    #[serde(default)]
    pub rack: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Place,
    Pass,
    Exchange,
    Resign,
    RackAdjustment,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Move {
    pub seat: u8,
    pub kind: Kind,
    /// The whole word a placement makes, letters already there included.
    #[serde(default)]
    pub word: String,
    #[serde(default)]
    pub x: u8,
    #[serde(default)]
    pub y: u8,
    #[serde(default)]
    pub down: bool,
    #[serde(default)]
    pub score: i32,
}

/// A player's message, or an entry from the game itself.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Message {
    Posted { player: String, body: String },
    EditionChanged { edition: String },
    MoveTimeLimitChanged { move_time_limit_seconds: u64 },
}

/// The name an account shows, where a script has given it none: `alice` is
/// Alice.
pub fn display_name(player: &str, names: &BTreeMap<String, String>) -> String {
    names.get(player).cloned().unwrap_or_else(|| {
        let mut letters = player.chars();
        letters
            .next()
            .map(|first| first.to_uppercase().chain(letters).collect())
            .unwrap_or_default()
    })
}

impl Game {
    /// The game as one viewer is sent it, or what is wrong with the script.
    pub fn view(
        &self,
        world: &str,
        viewer: &str,
        names: &BTreeMap<String, String>,
    ) -> Result<GameView, String> {
        let variant = Variant::new(&self.variant)
            .ok_or_else(|| format!("no edition is called {}", self.variant))?;
        let rules = variant.rules();
        let mut board = BoardState::new(&rules);
        let moves = self
            .moves
            .iter()
            .enumerate()
            .map(|(index, played)| played.record(index, &mut board, &rules))
            .collect::<Result<Vec<_>, _>>()?;
        let seats = self
            .seats
            .iter()
            .enumerate()
            .map(|(number, seat)| {
                let score = moves
                    .iter()
                    .filter(|m| usize::from(m.seat) == number)
                    .map(|m| m.score_delta)
                    .sum();
                seat.view(number as u8, score, viewer, viewer == self.creator, &rules)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut mentioned: Vec<&String> = self
            .seats
            .iter()
            .filter(|seat| seat.address.is_none() || seat.player.as_deref() == Some(viewer))
            .filter_map(|seat| seat.player.as_ref())
            .chain(self.messages.iter().filter_map(|message| match message {
                Message::Posted { player, .. } => Some(player),
                _ => None,
            }))
            .chain([&self.creator])
            .collect();
        mentioned.sort();
        mentioned.dedup();
        Ok(GameView {
            game_id: GameId(format!("{world}.{}", self.id)),
            version: self.version,
            turn: self.moves.len() as i64,
            status: match self.status {
                Status::Waiting => GameStatus::Waiting,
                Status::Active => GameStatus::Active,
                Status::Finished => GameStatus::Finished,
                Status::Aborted => GameStatus::Aborted,
            },
            creator: PlayerId(self.creator.clone()),
            language: rules.language.clone(),
            board_layout: rules.name.clone(),
            variant,
            current_seat: self.current_seat,
            winner_seat: self.winner_seat,
            final_bonus: self
                .final_bonus
                .map(|(seat, points)| FinalBonus { seat, points }),
            bag_count: self.bag,
            move_time_limit_seconds: self.move_time_limit_seconds,
            turn_started_at: now(),
            seats,
            board,
            moves,
            messages: self
                .messages
                .iter()
                .enumerate()
                .map(|(index, message)| ChatMessage {
                    id: format!("{world}.{}.{index}", self.id),
                    created_at: now(),
                    content: match message.clone() {
                        Message::Posted { player, body } => ChatContent::Posted {
                            player: PlayerId(player),
                            body,
                        },
                        Message::EditionChanged { edition } => {
                            ChatContent::EditionChanged { variant: edition }
                        }
                        Message::MoveTimeLimitChanged {
                            move_time_limit_seconds,
                        } => ChatContent::MoveTimeLimitChanged {
                            move_time_limit_seconds,
                        },
                    },
                })
                .collect(),
            players: mentioned
                .into_iter()
                .map(|player| PlayerRef {
                    id: PlayerId(player.clone()),
                    display_name: display_name(player, names),
                    current_rating: Some(1500.0),
                })
                .collect(),
        })
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

impl Seat {
    fn view(
        &self,
        number: u8,
        score: i32,
        viewer: &str,
        is_creator: bool,
        rules: &VariantRules,
    ) -> Result<SeatView, String> {
        let player = self.player.clone().map(PlayerId);
        let is_invited = matches!(self.state, State::ByName | State::ByEmail | State::Open);
        let state = match self.state {
            State::ByName => SeatState::Invited(Invitation::ByName {
                addressee: player
                    .clone()
                    .ok_or("a seat invited by name names a player")?,
            }),
            // Nobody but its addressee is told who that is (INV-6, INV-8).
            State::ByEmail => SeatState::Invited(Invitation::Email {
                addressee: player
                    .clone()
                    .filter(|_| self.player.as_deref() == Some(viewer)),
                address: self.address.clone().filter(|_| is_creator),
            }),
            State::Open => SeatState::Invited(Invitation::Open),
            State::Claimed => SeatState::Claimed,
            State::Declined => SeatState::Declined {
                address: self.address.clone().filter(|_| is_creator),
            },
            State::Withdrawn => SeatState::Withdrawn,
            State::Playing => {
                let rack = rack(&self.rack, rules)?;
                SeatState::Playing {
                    rack: if self.player.as_deref() == Some(viewer) {
                        SeatRack::Visible(rack)
                    } else {
                        SeatRack::Hidden(rack.count())
                    },
                    score,
                }
            }
            State::Departed => SeatState::Departed {
                score,
                how: Departure::Resigned,
            },
        };
        Ok(SeatView {
            id: SeatId(self.id),
            number,
            player: player.filter(|_| !is_invited),
            state,
        })
    }
}

fn letter(c: char, rules: &VariantRules) -> Result<Letter, String> {
    rules
        .alphabet
        .to_letter(&c.to_string())
        .ok_or_else(|| format!("{c} is not a letter of this edition"))
}

fn rack(tiles: &str, rules: &VariantRules) -> Result<Rack, String> {
    let mut rack = Rack::default();
    for c in tiles.chars() {
        if c == '?' {
            rack.blanks += 1;
        } else {
            rack.counts[usize::from(letter(c, rules)?.0)] += 1;
        }
    }
    Ok(rack)
}

impl Move {
    /// The move's record, with its tiles put on the board.
    fn record(
        &self,
        index: usize,
        board: &mut BoardState,
        rules: &VariantRules,
    ) -> Result<MoveRecord, String> {
        let mut positions = Vec::new();
        for (offset, c) in self.word.chars().enumerate() {
            let along = offset as u8;
            let position = if self.down {
                Position::new(self.x, self.y + along)
            } else {
                Position::new(self.x + along, self.y)
            };
            let letter = letter(c, rules)?;
            if usize::from(position.x) >= BoardState::WIDTH
                || usize::from(position.y) >= BoardState::HEIGHT
            {
                return Err(format!("{} runs off the board", self.word));
            }
            match board.get(position) {
                None => return Err(format!("{} runs off the board", self.word)),
                Some(BoardCell::Filled(there)) if there.letter == letter => {}
                Some(BoardCell::Filled(_)) => {
                    return Err(format!("{} does not fit the tiles there", self.word));
                }
                Some(BoardCell::Empty(_)) => {
                    let is_blank = false;
                    board.set(position, BoardCell::Filled(FilledCell { letter, is_blank }));
                    positions.push(position);
                }
            }
        }
        Ok(MoveRecord {
            number: index as i64 + 1,
            seat: self.seat,
            kind: match self.kind {
                Kind::Place => MoveKind::Place,
                Kind::Pass => MoveKind::Pass,
                Kind::Exchange => MoveKind::Exchange,
                Kind::Resign => MoveKind::Resign,
                Kind::RackAdjustment => MoveKind::RackAdjustment,
            },
            main_word: (self.kind == Kind::Place).then(|| self.word.clone()),
            score_delta: self.score,
            positions,
            elapsed_us: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(moves: &str) -> Game {
        serde_json::from_str(&format!(
            r#"{{"id":"a","status":"active","creator":"alice","seats":[
                {{"id":1,"state":"playing","player":"alice","rack":"CAT?"}},
                {{"id":2,"state":"playing","player":"bob","rack":"DOG"}},
                {{"id":3,"state":"by_email","player":"carol","address":"c@example.test"}}
            ],"moves":{moves}}}"#
        ))
        .expect("a script")
    }

    #[test]
    fn a_view_agrees_with_its_moves_and_survives_the_wire() {
        let game = game(
            r#"[{"seat":0,"kind":"place","word":"CAT","x":6,"y":7,"score":10},
                {"seat":1,"kind":"place","word":"CATS","x":6,"y":7,"score":6}]"#,
        );
        let view = game.view("w", "alice", &BTreeMap::new()).expect("a view");
        assert_eq!(view.moves[1].positions, [Position::new(9, 7)]);
        let scores: Vec<_> = view
            .seats
            .iter()
            .filter_map(|seat| match seat.state {
                SeatState::Playing { score, .. } => Some(score),
                _ => None,
            })
            .collect();
        assert_eq!(scores, [10, 6]);
        let sent = game_wire::game_to_dto(&view);
        assert_eq!(game_wire::game_from_dto(&sent).as_ref(), Ok(&view));
    }

    #[test]
    fn each_viewer_is_sent_what_they_may_know() {
        let game = game("[]");
        let of = |viewer| game.view("w", viewer, &BTreeMap::new()).unwrap();
        let racks = |viewer| -> Vec<bool> {
            of(viewer)
                .seats
                .iter()
                .filter_map(|seat| match &seat.state {
                    SeatState::Playing { rack, .. } => Some(matches!(rack, SeatRack::Visible(_))),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(racks("alice"), [true, false]);
        assert_eq!(racks("bob"), [false, true]);
        let invitation = |viewer| of(viewer).seats[2].state.clone();
        let email = |addressee: Option<&str>, address: Option<&str>| {
            SeatState::Invited(Invitation::Email {
                addressee: addressee.map(|id| PlayerId(id.to_string())),
                address: address.map(str::to_string),
            })
        };
        assert_eq!(invitation("alice"), email(None, Some("c@example.test")));
        assert_eq!(invitation("bob"), email(None, None));
        assert_eq!(invitation("carol"), email(Some("carol"), None));
    }

    #[test]
    fn a_word_that_does_not_fit_is_a_fault_in_the_script() {
        for moves in [
            r#"[{"seat":0,"kind":"place","word":"CAT","x":13,"y":7}]"#,
            r#"[{"seat":0,"kind":"place","word":"CAT","x":6,"y":7},
                {"seat":0,"kind":"place","word":"DOG","x":6,"y":7}]"#,
        ] {
            assert!(game(moves).view("w", "alice", &BTreeMap::new()).is_err());
        }
    }
}
