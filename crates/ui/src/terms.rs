//! What a game is played by, its edition and its time per move, as its creator
//! changes them before the start (71-07, *Setting up a game*).

use game_wire::{GameMessage, GameView};

use crate::new_game::{hours_from_seconds, hours_typed};

/// One of the two terms a creator may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Term {
    Edition,
    TimeLimit,
}

/// What its creator has done with one term of the open game.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Choice {
    /// What the control holds, once it has been touched.
    chosen: Option<String>,
    /// Why the last change asked for was not made.
    pub problem: Option<String>,
}

/// The terms chosen for the open game and not yet asked for: everybody invited
/// is told of a change, so choosing one does not send it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TermsDraft {
    edition: Choice,
    time_limit: Choice,
}

/// A term of the game as its control shows it.
fn of_game(term: Term, game: &GameView) -> String {
    match term {
        Term::Edition => game.variant.name().to_string(),
        Term::TimeLimit => hours_from_seconds(game.move_time_limit_seconds).to_string(),
    }
}

impl TermsDraft {
    pub fn of(&self, term: Term) -> &Choice {
        match term {
            Term::Edition => &self.edition,
            Term::TimeLimit => &self.time_limit,
        }
    }

    fn of_mut(&mut self, term: Term) -> &mut Choice {
        match term {
            Term::Edition => &mut self.edition,
            Term::TimeLimit => &mut self.time_limit,
        }
    }

    pub fn choose(&mut self, term: Term, chosen: String) {
        *self.of_mut(term) = Choice {
            chosen: Some(chosen),
            problem: None,
        };
    }

    /// The change was answered, so the control shows the game's own value again.
    pub fn settle(&mut self, term: Term, problem: Option<String>) {
        *self.of_mut(term) = Choice {
            chosen: None,
            problem,
        };
    }

    /// What the control shows.
    pub fn shown(&self, term: Term, game: &GameView) -> String {
        let chosen = self.of(term).chosen.clone();
        chosen.unwrap_or_else(|| of_game(term, game))
    }

    /// Whether the control shows something other than the game's own value.
    pub fn is_unsent(&self, term: Term, game: &GameView) -> bool {
        let chosen = self.of(term).chosen.as_deref();
        chosen.is_some_and(|chosen| chosen.trim() != of_game(term, game))
    }

    /// What asks for the change, or `None` where there is none the server would
    /// take.
    pub fn message(&self, term: Term, game: &GameView) -> Option<GameMessage> {
        if !self.is_unsent(term, game) {
            return None;
        }
        let chosen = self.shown(term, game);
        Some(match term {
            Term::Edition => GameMessage::EditionChanged { variant: chosen },
            Term::TimeLimit => GameMessage::MoveTimeLimitChanged {
                move_time_limit_seconds: u64::from(hours_typed(&chosen)?) * 3600,
            },
        })
    }

    /// Why the game may not start yet: its creator would think they had changed
    /// what they had only chosen.
    pub fn start_waits_for(&self, game: &GameView) -> Option<String> {
        let unsent = match (
            self.is_unsent(Term::Edition, game),
            self.is_unsent(Term::TimeLimit, game),
        ) {
            (true, true) => "the edition and the time per move",
            (true, false) => "the edition",
            (false, true) => "the time per move",
            (false, false) => return None,
        };
        Some(format!("Change {unsent}, or put it back, before you start"))
    }
}

/// Whether the game now has what the message asked for.
pub fn is_done(message: &GameMessage, game: &GameView) -> bool {
    match message {
        GameMessage::EditionChanged { variant } => game.variant.name() == variant,
        GameMessage::MoveTimeLimitChanged {
            move_time_limit_seconds,
        } => game.move_time_limit_seconds == *move_time_limit_seconds,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_views::view;

    fn chosen(term: Term, value: &str) -> TermsDraft {
        let mut draft = TermsDraft::default();
        draft.choose(term, value.to_string());
        draft
    }

    #[test]
    fn a_choice_is_unsent_until_it_is_the_games_own_value() {
        let mut game = view("g", 1);
        game.move_time_limit_seconds = 5 * 3600;
        let own = game.variant.name().to_string();
        assert_ne!(own, "german");
        for (draft, message, waits) in [
            (TermsDraft::default(), None, false),
            (chosen(Term::Edition, &own), None, false),
            (chosen(Term::TimeLimit, " 5 "), None, false),
            (
                chosen(Term::Edition, "german"),
                Some(GameMessage::EditionChanged {
                    variant: "german".to_string(),
                }),
                true,
            ),
            (
                chosen(Term::TimeLimit, "48"),
                Some(GameMessage::MoveTimeLimitChanged {
                    move_time_limit_seconds: 48 * 3600,
                }),
                true,
            ),
            // Nothing the server would take: not to be sent, nor started over.
            (chosen(Term::TimeLimit, ""), None, true),
            (chosen(Term::TimeLimit, "0"), None, true),
        ] {
            let term = match draft.edition.chosen {
                Some(_) => Term::Edition,
                None => Term::TimeLimit,
            };
            assert_eq!(draft.message(term, &game), message, "{draft:?}");
            assert_eq!(draft.start_waits_for(&game).is_some(), waits, "{draft:?}");
        }
    }

    #[test]
    fn an_answered_choice_shows_the_games_value_and_why_it_was_not_made() {
        let game = view("g", 1);
        let mut draft = chosen(Term::Edition, "german");
        assert_eq!(draft.shown(Term::Edition, &game), "german");
        draft.settle(Term::Edition, Some("No.".to_string()));
        assert_eq!(draft.shown(Term::Edition, &game), game.variant.name());
        assert_eq!(draft.of(Term::Edition).problem.as_deref(), Some("No."));
        assert_eq!(draft.start_waits_for(&game), None);
        draft.choose(Term::Edition, "german".to_string());
        assert_eq!(draft.of(Term::Edition).problem, None);
    }
}
