//! A new game from its button to its start (71-07, *Setting up a game*): the
//! seats and terms held in the page until the first invitation or the start
//! creates it, and the rows that add a seat.

use api::settings::{
    DEFAULT_MOVE_TIME_LIMIT_SECONDS, MAX_MOVE_TIME_LIMIT_SECONDS, MIN_MOVE_TIME_LIMIT_SECONDS,
};
use api::{CreateGameRequest, CreateSeatRequest, SeatClaim, SeatKind};
use game_wire::{GameId, NewSeat, PlayerId, SeatId};
use serde::{Deserialize, Serialize};

use crate::seats::{SeatRow, Standing, bot_name};

/// The engine whose bot is offered where the server's list of them has not come.
pub(crate) const DEFAULT_ENGINE_ID: &str = "greedy-v1";

const DEFAULT_EDITION: &str = "official";

/// Whole hours in a move time limit, rounded down. The panel takes its default
/// and bounds from the server's own limits (`api::settings`) through this, so
/// it refuses what the server would rather than sending it and reporting the
/// refusal afterwards; that holds while the limits are whole hours.
pub fn hours_from_seconds(seconds: u64) -> u32 {
    (seconds / 3600) as u32
}

/// The shortest and the longest time for a move, in hours.
pub fn hours_allowed() -> (u32, u32) {
    (
        hours_from_seconds(MIN_MOVE_TIME_LIMIT_SECONDS),
        hours_from_seconds(MAX_MOVE_TIME_LIMIT_SECONDS),
    )
}

/// The hours typed, or `None` where they are not a limit the server would take.
pub fn hours_typed(typed: &str) -> Option<u32> {
    let (least, most) = hours_allowed();
    let hours = typed.trim().parse().ok()?;
    (least..=most).contains(&hours).then_some(hours)
}

/// Why nobody can say whether a new game was created.
pub(crate) const ANSWER_LOST: &str = "The server's answer was lost.";

/// Where a new game has got to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    /// Only the page knows of it.
    Local,
    /// The server has been asked to create it, and to start it too or to invite
    /// somebody, and has not answered.
    Sending(Asked),
    /// It exists, and its state is the server's.
    #[serde(skip)]
    Created(GameId),
}

/// A seat that needs nobody's answer, so it waits in the page for the game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalSeat {
    Own,
    /// A bot by its engine.
    Bot(String),
    /// A bot by its account's name, as typed. Only the server knows whether
    /// there is such a bot, and says so when the game is created.
    BotNamed(String),
}

/// A new game. Its seats and terms are read only until it is created.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewGame {
    pub stage: Stage,
    /// Each with the number that stands for its seat's ID here.
    seats: Vec<(u32, LocalSeat)>,
    pub edition: String,
    /// The text in the box rather than a parsed number, so that what is shown
    /// is always what will be sent.
    pub hours: String,
    /// The rows that add a seat to it.
    pub rows: AddRows,
    /// An answer about it was lost, so the server may have saved it.
    pub may_be_saved: bool,
}

impl NewGame {
    pub fn new(seats: &[LocalSeat]) -> Self {
        let mut game = Self {
            stage: Stage::Local,
            seats: Vec::new(),
            edition: DEFAULT_EDITION.to_string(),
            hours: hours_from_seconds(DEFAULT_MOVE_TIME_LIMIT_SECONDS).to_string(),
            rows: AddRows::default(),
            may_be_saved: false,
        };
        for seat in seats {
            game.add(seat.clone());
        }
        game
    }

    pub fn add(&mut self, seat: LocalSeat) {
        let last = self.seats.iter().map(|(id, _)| *id).max();
        self.seats.push((last.map_or(0, |id| id + 1), seat));
    }

    pub fn remove(&mut self, seat: SeatId) {
        self.seats.retain(|(id, _)| *id != seat.0);
    }

    /// Its creation was asked for and nobody can say whether it was done, so it
    /// may exist. It is not asked for again until the player does.
    pub fn may_have_been_created(&mut self, why: &str, asked: Asked) {
        let done = match asked {
            Asked::Start => "The game may have been started",
            Asked::Seat(_) => "The invitation may have been sent",
        };
        self.stage = Stage::Local;
        self.may_be_saved = true;
        let problem = format!("{why} {done}: look for the game in your list before you try again.");
        self.rows.set_problem(asked, Some(problem));
    }

    pub fn swap(&mut self, a: SeatId, b: SeatId) {
        let place = |seat: SeatId| self.seats.iter().position(|(id, _)| *id == seat.0);
        if let (Some(a), Some(b)) = (place(a), place(b)) {
            self.seats.swap(a, b);
        }
    }

    /// The seats as the roster shows them, which is as it will show them once
    /// the game exists.
    pub fn seat_rows(&self, creator: &PlayerId, creator_name: &str) -> Vec<SeatRow> {
        self.seats
            .iter()
            .zip(0..)
            .map(|((id, seat), number)| {
                let row = SeatRow {
                    id: SeatId(*id),
                    number,
                    name: creator_name.to_string(),
                    is_bot: false,
                    player: Some(creator.clone()),
                    standing: Standing::Claimed,
                    score: 0,
                    tiles: None,
                    rating: None,
                };
                match seat {
                    LocalSeat::Own => row,
                    LocalSeat::Bot(engine) => SeatRow {
                        name: engine.clone(),
                        is_bot: true,
                        player: None,
                        ..row
                    },
                    LocalSeat::BotNamed(name) => SeatRow {
                        name: name.clone(),
                        is_bot: true,
                        player: None,
                        ..row
                    },
                }
            })
            .collect()
    }

    /// The time for a move, or `None` where the box holds none the server
    /// would take.
    pub fn hours(&self) -> Option<u32> {
        hours_typed(&self.hours)
    }

    /// What creates the game: its seats in the order shown, then the one being
    /// invited. With nobody invited it asks for the start as well. `None` while
    /// the time limit is not one the server would take.
    ///
    /// The server takes one seat by the creator's claim, so a second of theirs
    /// goes by name, which it gives them on the spot.
    pub fn request(
        &self,
        creator_name: &str,
        invited: Option<&NewSeat>,
    ) -> Option<CreateGameRequest> {
        let hours = self.hours()?;
        let mut has_claimed = false;
        let own = |claim| human(creator_name, claim);
        let named = |name: &str| {
            let display_name = name.to_string();
            human(name, SeatClaim::Named { display_name })
        };
        let mut seats: Vec<CreateSeatRequest> = self
            .seats
            .iter()
            .map(|(_, seat)| match seat {
                LocalSeat::Bot(engine) => bot(engine),
                LocalSeat::BotNamed(name) => named(name),
                LocalSeat::Own if std::mem::replace(&mut has_claimed, true) => named(creator_name),
                LocalSeat::Own => own(SeatClaim::Creator),
            })
            .collect();
        seats.extend(invited.map(|seat| match seat {
            NewSeat::Own => own(SeatClaim::Creator),
            NewSeat::Bot { player } => bot(&player.0),
            NewSeat::ByName { display_name } => named(display_name),
            NewSeat::ByEmail { email } => human(
                email,
                SeatClaim::Email {
                    email: email.clone(),
                },
            ),
            NewSeat::Open => human("Open seat", SeatClaim::Open),
        }));
        Some(CreateGameRequest {
            seats,
            seed: None,
            variant: Some(self.edition.clone()),
            language: None,
            board_layout: None,
            move_time_limit_seconds: Some(u64::from(hours) * 3600),
            start: invited.is_none(),
        })
    }
}

fn human(name: &str, claim: SeatClaim) -> CreateSeatRequest {
    CreateSeatRequest {
        kind: SeatKind::Human,
        display_name: name.to_string(),
        engine_id: None,
        claim: Some(claim),
    }
}

fn bot(engine: &str) -> CreateSeatRequest {
    CreateSeatRequest {
        kind: SeatKind::Engine,
        display_name: "Greedy".to_string(),
        engine_id: Some(engine.to_string()),
        claim: None,
    }
}

/// The seat to add in the page, where it is one that invites nobody. The
/// creator's own name is their own seat, in whatever case it is typed, as it is
/// to the server. A bot's name is that bot's seat, as no person's may end so
/// (ACC-7).
pub fn local_seat(seat: &NewSeat, creator_name: &str) -> Option<LocalSeat> {
    match seat {
        NewSeat::Own => Some(LocalSeat::Own),
        NewSeat::Bot { player } => Some(LocalSeat::Bot(player.0.clone())),
        NewSeat::ByName { display_name }
            if display_name.to_lowercase() == creator_name.to_lowercase() =>
        {
            Some(LocalSeat::Own)
        }
        NewSeat::ByName { display_name } if bot_name(display_name).is_some() => {
            Some(LocalSeat::BotNamed(display_name.clone()))
        }
        NewSeat::ByName { .. } | NewSeat::ByEmail { .. } | NewSeat::Open => None,
    }
}

// ----- the rows that add a seat -----------------------------------------------

/// The ways to add a seat to a game that has not started, each a row of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AddedSeat {
    Named,
    Email,
    Open,
    Bot,
    Own,
}

impl AddedSeat {
    /// In the order shown.
    pub const ALL: [Self; 5] = [Self::Open, Self::Named, Self::Email, Self::Bot, Self::Own];

    /// The seat to ask the server for, or `None` while a name or an address is
    /// still wanted. A bot is given by its engine, as the server lists it.
    pub fn new_seat(self, typed: &str) -> Option<NewSeat> {
        let typed = typed.trim().to_string();
        match self {
            Self::Open => return Some(NewSeat::Open),
            Self::Own => return Some(NewSeat::Own),
            _ if typed.is_empty() => return None,
            Self::Named => NewSeat::ByName {
                display_name: typed,
            },
            Self::Email => NewSeat::ByEmail { email: typed },
            Self::Bot => NewSeat::Bot {
                player: PlayerId(typed),
            },
        }
        .into()
    }
}

/// What a creator may be refused while setting a game up, each answered where
/// it was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Asked {
    Seat(AddedSeat),
    Start,
}

/// What the rows that add a seat hold, and what each was last refused for.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AddRows {
    name: String,
    email: String,
    /// The engine chosen, or empty for the first the server lists.
    bot: String,
    problem: Vec<(Asked, String)>,
}

impl AddRows {
    fn control(&mut self, row: AddedSeat) -> Option<&mut String> {
        match row {
            AddedSeat::Named => Some(&mut self.name),
            AddedSeat::Email => Some(&mut self.email),
            AddedSeat::Bot => Some(&mut self.bot),
            AddedSeat::Open | AddedSeat::Own => None,
        }
    }

    /// What was typed or chosen in a row.
    pub fn typed(&self, row: AddedSeat) -> &str {
        match row {
            AddedSeat::Named => &self.name,
            AddedSeat::Email => &self.email,
            AddedSeat::Bot => &self.bot,
            AddedSeat::Open | AddedSeat::Own => "",
        }
    }

    pub fn set_typed(&mut self, row: AddedSeat, typed: String) {
        self.set_problem(Asked::Seat(row), None);
        if let Some(control) = self.control(row) {
            *control = typed;
        }
    }

    pub fn problem(&self, asked: Asked) -> Option<&str> {
        let mut problems = self.problem.iter();
        problems.find_map(|(of, problem)| (*of == asked).then_some(problem.as_str()))
    }

    pub fn set_problem(&mut self, asked: Asked, problem: Option<String>) {
        self.problem.retain(|(of, _)| *of != asked);
        self.problem.extend(problem.map(|problem| (asked, problem)));
    }

    /// The seat asked for with this text was added. Anything typed since is
    /// for the next one.
    pub fn added(&mut self, row: AddedSeat, typed: &str) {
        self.set_problem(Asked::Seat(row), None);
        if let Some(control) = self.control(row).filter(|control| *control == typed) {
            control.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_name(name: &str) -> NewSeat {
        NewSeat::ByName {
            display_name: name.to_string(),
        }
    }

    fn greedy() -> LocalSeat {
        LocalSeat::Bot(DEFAULT_ENGINE_ID.to_string())
    }

    fn order(game: &NewGame) -> Vec<(u8, bool)> {
        game.seat_rows(&PlayerId("alice".to_string()), "Alice")
            .iter()
            .map(|row| (row.number, row.is_bot))
            .collect()
    }

    #[test]
    fn seats_are_added_moved_and_removed_in_the_page() {
        let mut game = NewGame::new(&[LocalSeat::Own, greedy()]);
        let ids = |game: &NewGame| {
            game.seats
                .iter()
                .map(|(id, _)| SeatId(*id))
                .collect::<Vec<_>>()
        };
        let [own, bot] = ids(&game)[..] else {
            panic!("two seats");
        };
        game.swap(own, bot);
        assert_eq!(order(&game), [(0, true), (1, false)]);
        game.swap(own, SeatId(99));
        assert_eq!(
            order(&game),
            [(0, true), (1, false)],
            "nothing to swap with"
        );
        game.remove(own);
        game.add(greedy());
        assert_eq!(order(&game), [(0, true), (1, true)]);
        assert_ne!(ids(&game)[0], ids(&game)[1]);
    }

    #[test]
    fn the_request_has_the_seats_in_order_then_the_one_invited() {
        let seats = [
            LocalSeat::Bot("steady-v2".to_string()),
            LocalSeat::Own,
            LocalSeat::Own,
            LocalSeat::BotNamed("Rex (bot)".to_string()),
        ];
        let mut game = NewGame::new(&seats);
        game.hours = " 5 ".to_string();
        game.edition = "german".to_string();
        let request = game.request("Alice", Some(&by_name("Bob"))).unwrap();
        let named = |name: &str| {
            Some(SeatClaim::Named {
                display_name: name.to_string(),
            })
        };
        let claims: Vec<_> = request
            .seats
            .iter()
            .map(|seat| seat.claim.clone())
            .collect();
        // The server refuses a second creator's claim.
        assert_eq!(
            claims,
            [
                None,
                Some(SeatClaim::Creator),
                named("Alice"),
                named("Rex (bot)"),
                named("Bob")
            ]
        );
        assert_eq!(request.seats[0].engine_id.as_deref(), Some("steady-v2"));
        assert_eq!(request.variant.as_deref(), Some("german"));
        assert_eq!(request.move_time_limit_seconds, Some(5 * 3600));
        assert!(!request.start);
        assert!(game.request("Alice", None).unwrap().start);
    }

    #[test]
    fn a_time_limit_the_server_would_refuse_asks_for_nothing() {
        let mut game = NewGame::new(&[greedy(), greedy()]);
        assert!(game.request("Alice", None).is_some());
        let (least, most) = hours_allowed();
        for (hours, is_allowed) in [
            (least.to_string(), true),
            (most.to_string(), true),
            ((least - 1).to_string(), false),
            ((most + 1).to_string(), false),
            (String::new(), false),
            ("1.5".to_string(), false),
        ] {
            game.hours = hours.clone();
            assert_eq!(game.request("Alice", None).is_some(), is_allowed, "{hours}");
        }
    }

    #[test]
    fn only_a_seat_that_invites_nobody_is_added_in_the_page() {
        for (seat, expected) in [
            (NewSeat::Own, Some(LocalSeat::Own)),
            (by_name("aLICE"), Some(LocalSeat::Own)),
            (by_name("Alicia"), None),
            (
                by_name("Rex (BOT)"),
                Some(LocalSeat::BotNamed("Rex (BOT)".to_string())),
            ),
            (by_name("Rex (bots)"), None),
            (by_name("bot"), None),
            (by_name("日本語です"), None),
            (NewSeat::Open, None),
            (
                NewSeat::Bot {
                    player: PlayerId(DEFAULT_ENGINE_ID.to_string()),
                },
                Some(greedy()),
            ),
            (
                NewSeat::ByEmail {
                    email: "alice".to_string(),
                },
                None,
            ),
        ] {
            assert_eq!(local_seat(&seat, "Alice"), expected, "{seat:?}");
        }
    }

    #[test]
    fn a_seat_is_asked_for_once_it_says_who_it_is_for() {
        for (row, typed, expected) in [
            (AddedSeat::Named, "  ", None),
            (AddedSeat::Named, " Bob ", Some(by_name("Bob"))),
            (AddedSeat::Email, "", None),
            (
                AddedSeat::Email,
                "a@example.test",
                Some(NewSeat::ByEmail {
                    email: "a@example.test".to_string(),
                }),
            ),
            (AddedSeat::Open, "", Some(NewSeat::Open)),
            (AddedSeat::Own, "", Some(NewSeat::Own)),
            (AddedSeat::Bot, "", None),
            (
                AddedSeat::Bot,
                "steady-v2",
                Some(NewSeat::Bot {
                    player: PlayerId("steady-v2".to_string()),
                }),
            ),
        ] {
            assert_eq!(row.new_seat(typed), expected, "{row:?} {typed:?}");
        }
    }

    #[test]
    fn a_seat_added_clears_its_own_row_and_leaves_what_was_typed_since() {
        let mut rows = AddRows::default();
        rows.set_typed(AddedSeat::Named, "Bob".to_string());
        rows.set_typed(AddedSeat::Email, "a@example.test".to_string());
        let named = Asked::Seat(AddedSeat::Named);
        rows.set_problem(named, Some("No.".to_string()));
        rows.set_problem(Asked::Start, Some("Not yet.".to_string()));
        rows.added(AddedSeat::Named, "Bo");
        assert_eq!(rows.typed(AddedSeat::Named), "Bob");
        assert_eq!(rows.problem(named), None);
        rows.added(AddedSeat::Named, "Bob");
        assert_eq!(rows.typed(AddedSeat::Named), "");
        assert_eq!(rows.typed(AddedSeat::Email), "a@example.test");
        assert_eq!(rows.problem(Asked::Start), Some("Not yet."));
        // Typing again answers the refusal of that row alone.
        rows.set_problem(named, Some("No.".to_string()));
        rows.set_typed(AddedSeat::Email, String::new());
        assert_eq!(rows.problem(named), Some("No."));
        rows.set_typed(AddedSeat::Named, "B".to_string());
        assert_eq!(rows.problem(named), None);
    }
}
