//! The new games being set up (71-07, *Setting up a game*): one may be in the
//! panel, and the others are rows in the list. The ones not yet saved are kept
//! through a reload of the page, for the account that set them up.

use game_wire::GameId;
use serde::{Deserialize, Serialize};

use crate::new_game::{ANSWER_LOST, NewGame, Stage};

/// A new game's name in this page, never used for another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewGameId(u32);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NewGames {
    /// In the order they were begun.
    games: Vec<(NewGameId, NewGame)>,
    in_panel: Option<NewGameId>,
    next: u32,
}

impl std::fmt::Display for NewGameId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl NewGames {
    /// Puts another new game in the panel.
    pub fn begin(&mut self, game: NewGame) {
        self.put_away();
        let id = NewGameId(self.next);
        self.next += 1;
        self.games.push((id, game));
        self.in_panel = Some(id);
    }

    pub fn get(&self, id: NewGameId) -> Option<&NewGame> {
        self.games
            .iter()
            .find_map(|(known, game)| (*known == id).then_some(game))
    }

    pub fn get_mut(&mut self, id: NewGameId) -> Option<&mut NewGame> {
        self.games
            .iter_mut()
            .find_map(|(known, game)| (*known == id).then_some(game))
    }

    pub fn in_panel(&self) -> Option<(NewGameId, &NewGame)> {
        let id = self.in_panel?;
        Some((id, self.get(id)?))
    }

    /// The ones to list: all but the one in the panel, the latest begun first.
    pub fn listed(&self) -> impl Iterator<Item = &(NewGameId, NewGame)> {
        self.games
            .iter()
            .rev()
            .filter(|(id, _)| self.in_panel != Some(*id))
    }

    pub fn choose(&mut self, id: NewGameId) {
        if self.in_panel != Some(id) && self.get(id).is_some() {
            self.put_away();
            self.in_panel = Some(id);
        }
    }

    pub fn remove(&mut self, id: NewGameId) {
        self.games.retain(|(known, _)| *known != id);
        self.in_panel = self.in_panel.filter(|shown| *shown != id);
    }

    /// Empties the panel. A game that exists is then in the list as any other
    /// game is; the rest are kept here.
    pub fn put_away(&mut self) {
        if let Some(id) = self.in_panel.take()
            && let Some(NewGame {
                stage: Stage::Created(_),
                ..
            }) = self.get(id)
        {
            self.remove(id);
        }
    }

    /// The other game is now the open one, or none is. The panel stays where
    /// the game in it is the one opened, or where closing a game leaves one that
    /// is not yet saved.
    pub fn opened(&mut self, game: Option<&GameId>) {
        let stays = match (self.in_panel().map(|(_, shown)| &shown.stage), game) {
            (Some(Stage::Created(shown)), Some(game)) => shown == game,
            (Some(stage), None) => !matches!(stage, Stage::Created(_)),
            (Some(_), Some(_)) => false,
            (None, _) => true,
        };
        if !stays {
            self.put_away();
        }
    }

    /// What a reload keeps: a game that exists is the server's to give.
    fn unsaved(&self) -> Self {
        let mut kept = self.clone();
        kept.games
            .retain(|(_, game)| !matches!(game.stage, Stage::Created(_)));
        kept.in_panel = kept.in_panel().map(|(id, _)| id);
        kept
    }
}

/// The new games kept through a reload, with the account they belong to.
#[derive(Serialize, Deserialize)]
struct Kept {
    player: String,
    games: NewGames,
}

/// What to keep for this player, or `None` for nothing.
pub fn to_keep(player: &str, games: &NewGames) -> Option<String> {
    let games = games.unsaved();
    if games.games.is_empty() {
        return None;
    }
    let player = player.to_string();
    serde_json::to_string(&Kept { player, games }).ok()
}

/// The new games kept, where they are this player's and can be read. The answer
/// to one that was being created went to the page before.
pub fn taken_back(kept: &str, player: &str) -> Option<NewGames> {
    let mut kept: Kept = serde_json::from_str(kept).ok()?;
    if kept.player != player {
        return None;
    }
    for (_, game) in &mut kept.games.games {
        if let Stage::Sending(asked) = game.stage {
            game.may_have_been_created(ANSWER_LOST, asked);
        }
    }
    Some(kept.games)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::new_game::{AddedSeat, Asked, LocalSeat};

    fn begun(games: &mut NewGames, hours: &str) -> NewGameId {
        let mut game = NewGame::new(&[LocalSeat::Own]);
        game.hours = hours.to_string();
        games.begin(game);
        games.in_panel().expect("it is in the panel").0
    }

    fn listed(games: &NewGames) -> Vec<&str> {
        games
            .listed()
            .map(|(_, game)| game.hours.as_str())
            .collect()
    }

    fn shown(games: &NewGames) -> Option<&str> {
        games.in_panel().map(|(_, game)| game.hours.as_str())
    }

    fn created() -> Stage {
        Stage::Created(GameId("a".to_string()))
    }

    #[test]
    fn a_new_game_leaves_the_panel_for_the_list_and_comes_back() {
        let mut games = NewGames::default();
        let first = begun(&mut games, "1");
        let second = begun(&mut games, "2");
        begun(&mut games, "3");
        assert_eq!((shown(&games), listed(&games)), (Some("3"), vec!["2", "1"]));
        games.choose(first);
        assert_eq!((shown(&games), listed(&games)), (Some("1"), vec!["3", "2"]));
        games.opened(None);
        assert_eq!(shown(&games), Some("1"), "closing a game leaves it");
        games.opened(Some(&GameId("a".to_string())));
        assert_eq!((shown(&games), listed(&games)), (None, vec!["3", "2", "1"]));
        games.choose(second);
        games.remove(second);
        assert_eq!((shown(&games), listed(&games)), (None, vec!["3", "1"]));
        games.choose(second);
        assert_eq!(shown(&games), None, "it is gone");
        assert_ne!(begun(&mut games, "4"), second);
    }

    /// Once it exists it is the server's to list.
    #[test]
    fn a_game_that_exists_stays_while_it_is_open_and_is_not_kept() {
        for (then, stays) in [(Some("a"), true), (Some("b"), false), (None, false)] {
            let mut games = NewGames::default();
            let id = begun(&mut games, "1");
            games.get_mut(id).expect("it is there").stage = created();
            assert_eq!(to_keep("alice", &games), None);
            games.opened(then.map(|game| GameId(game.to_string())).as_ref());
            assert_eq!(games.get(id).is_some(), stays, "{then:?}");
            assert_eq!(listed(&games), Vec::<&str>::new());
        }
    }

    #[test]
    fn unsaved_games_are_kept_as_they_were_for_their_own_player() {
        let mut games = NewGames::default();
        assert_eq!(to_keep("alice", &games), None);
        let first = begun(&mut games, "1");
        begun(&mut games, "2");
        let rows = &mut games.get_mut(first).expect("it is there").rows;
        rows.set_typed(AddedSeat::Named, "Bob".to_string());
        rows.set_problem(Asked::Seat(AddedSeat::Named), Some("No.".to_string()));
        games.choose(first);
        let kept = to_keep("alice", &games).expect("there is something to keep");
        assert_eq!(taken_back(&kept, "alice"), Some(games));
        assert_eq!(taken_back(&kept, "bob"), None);
        for unreadable in ["", "nonsense", "{}", r#"{"player":"alice","games":[]}"#] {
            assert_eq!(taken_back(unreadable, "alice"), None, "{unreadable}");
        }
    }

    #[test]
    fn one_kept_while_its_answer_was_awaited_comes_back_with_the_answer_lost() {
        for asked in [Asked::Start, Asked::Seat(AddedSeat::Email)] {
            let mut games = NewGames::default();
            let id = begun(&mut games, "1");
            games.get_mut(id).expect("it is there").stage = Stage::Sending(asked);
            let kept = to_keep("alice", &games).expect("it is kept");
            let back = taken_back(&kept, "alice").expect("it is read");
            let game = back.get(id).expect("it is there");
            assert_eq!(game.stage, Stage::Local);
            assert!(game.may_be_saved);
            assert!(game.rows.problem(asked).is_some());
        }
    }
}
