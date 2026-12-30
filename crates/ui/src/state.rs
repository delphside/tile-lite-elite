//! What the client holds of a game, and what it works out from it (71-07,
//! *The model*).
//!
//! Three things are held, each on its own: which game is selected, the last
//! state the server sent for it, and the moves being composed. A handler
//! changes the one it is about and clears nothing else. What is on the screen
//! is worked out here by matching the three, so a word being composed goes
//! away because it no longer matches, never because somebody remembered to
//! clear it.
//!
//! Every function here is pure, so each rule has a table of cases below.

use std::collections::HashMap;

use game_wire::{
    GameId, GameStatus, GameView, MoveKind, MoveRecord, PlayerId, SeatRack, SeatState,
};
use rules_shared::{BoardCell, BoardState, Direction, Position, Rack, Tile};

/// The most moves playback may be behind (docs/4.4.1, *Product settings held
/// in code*). Past it, the older ones are drawn at once.
pub const MAX_UNSHOWN_MOVES: usize = 10;

/// How long playback holds each move before drawing the next (docs/4.4.1).
pub const MOVE_HOLD_MS: u64 = 600;

// ----- the cache ------------------------------------------------------------

/// Whether a state from the server replaces the one held.
///
/// A state of a game that is not selected never does: a slow answer for the
/// game just left would otherwise replace the one now open. Of the selected
/// game, the higher version wins, whichever of the answer and the socket
/// brought it.
pub fn should_apply_update(
    selected: Option<&GameId>,
    held: Option<&GameView>,
    incoming: &GameView,
) -> bool {
    if selected != Some(&incoming.game_id) {
        return false;
    }
    match held {
        Some(held) if held.game_id == incoming.game_id => incoming.version > held.version,
        _ => true,
    }
}

/// The state held, if it is the selected game's. While a newly selected game
/// loads, there is none.
pub fn current_view<'a>(
    selected: Option<&GameId>,
    held: Option<&'a GameView>,
) -> Option<&'a GameView> {
    held.filter(|view| selected == Some(&view.game_id))
}

// ----- the viewer's seats ---------------------------------------------------

/// The turn-order numbers of the seats this player is playing, in order. A
/// player may hold several (GAME-4).
pub fn seats_played_by(view: &GameView, viewer: Option<&PlayerId>) -> Vec<u8> {
    let Some(viewer) = viewer else {
        return Vec::new();
    };
    view.seats
        .iter()
        .filter(|seat| {
            seat.player.as_ref() == Some(viewer) && matches!(seat.state, SeatState::Playing { .. })
        })
        .map(|seat| seat.number)
        .collect()
}

/// The turn-order numbers of every seat this player has held, one they have
/// left the game from included.
pub fn seats_held_by(view: &GameView, viewer: Option<&PlayerId>) -> Vec<u8> {
    view.seats
        .iter()
        .filter(|seat| viewer.is_some() && seat.player.as_ref() == viewer)
        .map(|seat| seat.number)
        .collect()
}

/// The rack of a seat the viewer may see, by its turn-order number.
pub fn visible_rack(view: &GameView, seat: u8) -> Option<&Rack> {
    view.seats
        .iter()
        .find(|s| s.number == seat)
        .and_then(|s| match &s.state {
            SeatState::Playing {
                rack: SeatRack::Visible(rack),
                ..
            } => Some(rack),
            _ => None,
        })
}

/// A player's own choice of which of their seats to compose for. It holds until
/// the turn next reaches one of their seats, or one of them resigns once the
/// turn has moved on. Both are worked out from the moves played since, so
/// nothing has to clear it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatChoice {
    pub game: GameId,
    pub seat: u8,
    /// How many moves the game had when it was made, and the seat on turn.
    pub moves: usize,
    pub on_turn: u8,
    /// The seats they had then: one that has resigned since still ended it.
    pub own: Vec<u8>,
}

impl SeatChoice {
    fn stands(&self, view: &GameView, own: &[u8]) -> bool {
        if self.game != view.game_id || !own.contains(&self.seat) || view.moves.len() < self.moves {
            return false;
        }
        // The turn the choice was made in lasts until the seat on turn moves:
        // anybody else's move before that is a resignation. Each move after it,
        // and now, is a turn that came later.
        let mut later = view.moves[self.moves..]
            .iter()
            .map(|m| m.seat)
            .chain([view.current_seat])
            .skip_while(|seat| *seat != self.on_turn)
            .skip(1);
        !later.any(|seat| self.own.contains(&seat))
    }
}

/// The seat the player composes for: their choice if it still stands,
/// otherwise the one of theirs that is on turn or comes round next.
pub fn acting_seat(
    view: &GameView,
    viewer: Option<&PlayerId>,
    choice: Option<&SeatChoice>,
) -> Option<u8> {
    let own = seats_played_by(view, viewer);
    if let Some(choice) = choice
        && choice.stands(view, &own)
    {
        return Some(choice.seat);
    }
    own.iter()
        .copied()
        .find(|seat| *seat >= view.current_seat)
        .or_else(|| own.first().copied())
}

// ----- the move being composed ----------------------------------------------

/// Which game and seat a composition belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CompositionKey {
    pub game: GameId,
    pub seat: u8,
}

/// A tile put on the board and not yet played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedTile {
    /// The square, counted along the rows from the top left.
    pub cell: usize,
    /// Its place in the rack as `rack_tiles` counts it.
    pub rack_tile_id: usize,
    /// A blank says what it stands for once the player has chosen.
    pub tile: Tile,
}

/// A move or an exchange somebody is part way through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composition {
    pub staged: Vec<StagedTile>,
    /// The square the next letter typed goes to.
    pub cursor: Option<usize>,
    /// Set by the direction button, and read only while one tile is staged.
    pub direction: Option<Direction>,
    /// `Some` while choosing tiles to exchange: each by its place in the
    /// rack when it was chosen, with what it is.
    pub exchange: Option<Vec<(usize, Tile)>>,
}

/// The key of what the player is composing: the game open, and the seat they
/// are acting for.
pub fn current_key(
    view: &GameView,
    viewer: Option<&PlayerId>,
    choice: Option<&SeatChoice>,
) -> Option<CompositionKey> {
    Some(CompositionKey {
        game: view.game_id.clone(),
        seat: acting_seat(view, viewer, choice)?,
    })
}

/// Whether a composition still fits its game: the game is in play, every
/// square it uses is empty on the board drawn, and every tile it uses is still
/// in the seat's rack.
///
/// `board` is the board on the screen. While playback is behind it is older
/// than the one held, so a word goes when the move that took its square is
/// drawn, not before.
pub fn composition_fits(
    view: &GameView,
    board: &BoardState,
    key: &CompositionKey,
    composition: &Composition,
) -> bool {
    if key.game != view.game_id || view.status != GameStatus::Active {
        return false;
    }
    let Some(rack) = visible_rack(view, key.seat) else {
        return false;
    };
    composition
        .staged
        .iter()
        .all(|staged| cell_is_empty(board, staged.cell))
        && rack_holds(rack, composition.staged.iter().map(|staged| staged.tile))
        && composition
            .exchange
            .as_ref()
            .is_none_or(|chosen| rack_holds(rack, chosen.iter().map(|(_, tile)| *tile)))
}

/// The composition to show for `key`, or none. A cursor left on a square that
/// has since been filled is dropped.
pub fn live_composition(
    view: &GameView,
    board: &BoardState,
    key: &CompositionKey,
    compositions: &HashMap<CompositionKey, Composition>,
) -> Option<Composition> {
    let composition = compositions.get(key)?;
    if !composition_fits(view, board, key, composition) {
        return None;
    }
    let mut live = composition.clone();
    live.cursor = live.cursor.filter(|cell| cell_is_empty(board, *cell));
    Some(live)
}

/// Drops the compositions of this game that no longer fit it, so that drawing
/// the same letter again cannot bring one back. Called wherever the board drawn
/// changes: when a state arrives and when playback takes a step. Leaving a game
/// drops nothing.
pub fn drop_ended(
    view: &GameView,
    board: &BoardState,
    compositions: &mut HashMap<CompositionKey, Composition>,
) {
    compositions.retain(|key, composition| {
        key.game != view.game_id || composition_fits(view, board, key, composition)
    });
}

fn cell_is_empty(board: &BoardState, cell: usize) -> bool {
    matches!(board.cells.get(cell), Some(BoardCell::Empty(_)))
}

/// Whether the rack has all these tiles at once. A blank counts as a blank,
/// whatever it stands for.
fn rack_holds(rack: &Rack, tiles: impl Iterator<Item = Tile>) -> bool {
    let mut left = *rack;
    for tile in tiles {
        let count = match tile {
            Tile::Blank { .. } => &mut left.blanks,
            Tile::Letter(letter) => match left.counts.get_mut(usize::from(letter.0)) {
                Some(count) => count,
                None => return false,
            },
        };
        let Some(fewer) = count.checked_sub(1) else {
            return false;
        };
        *count = fewer;
    }
    true
}

// ----- playback -------------------------------------------------------------

/// How much of the selected game's history is drawn (71-07, *Every move is
/// shown*).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playback {
    pub game: GameId,
    /// How many of the game's move records are drawn.
    pub shown: usize,
}

impl Playback {
    /// The playback after a state has arrived.
    ///
    /// A game just selected, the first state of a new socket (`fresh`) and an
    /// aborted game are drawn whole. Otherwise what was drawn stays, except
    /// that the player's own move is drawn at once and no more than
    /// `MAX_UNSHOWN_MOVES` may wait.
    pub fn after(held: Option<&Self>, view: &GameView, own_seats: &[u8], fresh: bool) -> Self {
        let total = view.moves.len();
        let shown = match held {
            Some(held)
                if !fresh
                    && held.game == view.game_id
                    && held.shown <= total
                    && view.status != GameStatus::Aborted =>
            {
                let through_own = view
                    .moves
                    .iter()
                    .rposition(|m| m.kind.is_turn() && own_seats.contains(&m.seat))
                    .map_or(0, |index| index + 1);
                held.shown
                    .max(through_own)
                    .max(total.saturating_sub(MAX_UNSHOWN_MOVES))
            }
            _ => total,
        };
        Self {
            game: view.game_id.clone(),
            shown,
        }
    }

    /// Draws the next move. Says whether there was one to draw.
    pub fn step(&mut self, view: &GameView) -> bool {
        let is_behind = self.is_behind(view);
        self.shown += usize::from(is_behind);
        is_behind
    }

    /// Whether moves of this state are still to be drawn.
    pub fn is_behind(&self, view: &GameView) -> bool {
        self.game == view.game_id && self.shown < view.moves.len()
    }
}

/// The game as drawn: the state held, less the moves not yet shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Drawn {
    pub board: BoardState,
    /// Moves are still to be drawn: nothing may be staged, played, passed or
    /// exchanged.
    pub behind: bool,
    /// The seat whose turn the screen names.
    pub seat_on_turn: u8,
    /// How many of `view.moves` are drawn.
    pub shown: usize,
}

impl Drawn {
    pub fn new(view: &GameView, playback: Option<&Playback>) -> Self {
        let shown = playback
            .filter(|playback| playback.game == view.game_id)
            .map_or(view.moves.len(), |playback| {
                playback.shown.min(view.moves.len())
            });
        let unshown = &view.moves[shown..];
        let mut board = view.board;
        if !unshown.is_empty() {
            let bare = BoardState::new(&view.variant.rules());
            for position in unshown.iter().flat_map(|m| &m.positions) {
                if let Some(cell) = bare.get(*position) {
                    board.set(*position, *cell);
                }
            }
        }
        Self {
            board,
            behind: !unshown.is_empty(),
            seat_on_turn: unshown
                .iter()
                .find(|m| m.kind.is_turn())
                .map_or(view.current_seat, |m| m.seat),
            shown,
        }
    }

    /// The moves drawn so far.
    pub fn moves<'a>(&self, view: &'a GameView) -> &'a [MoveRecord] {
        &view.moves[..self.shown.min(view.moves.len())]
    }

    /// A seat's score as drawn: its score less what the unshown moves added.
    pub fn score(&self, view: &GameView, seat: u8) -> Option<i32> {
        let score = view
            .seats
            .iter()
            .find(|s| s.number == seat)
            .and_then(|s| match s.state {
                SeatState::Playing { score, .. } | SeatState::Departed { score, .. } => Some(score),
                _ => None,
            })?;
        let to_come: i32 = view.moves[self.shown.min(view.moves.len())..]
            .iter()
            .filter(|m| m.seat == seat)
            .map(|m| m.score_delta)
            .sum();
        Some(score - to_come)
    }

    /// The last turn drawn. An end-of-game rack adjustment is not a turn.
    pub fn last_turn<'a>(&self, view: &'a GameView) -> Option<&'a MoveRecord> {
        self.moves(view).iter().rev().find(|m| m.kind.is_turn())
    }

    /// The squares of the move just played, to mark them. A seat leaving the
    /// game is not a play, so it leaves the mark where it was.
    pub fn just_played<'a>(&self, view: &'a GameView) -> &'a [Position] {
        self.moves(view)
            .iter()
            .rev()
            .find(|m| {
                matches!(
                    m.kind,
                    MoveKind::Place | MoveKind::Pass | MoveKind::Exchange
                )
            })
            .map_or(&[], |m| &m.positions)
    }

    /// Whether the game's result may be shown: it is over, and its last move
    /// has been drawn. An abort plays no move, so it shows at once.
    pub fn result_is_due(&self, view: &GameView) -> bool {
        match view.status {
            GameStatus::Aborted => true,
            GameStatus::Finished => !self.behind,
            GameStatus::Waiting | GameStatus::Active => false,
        }
    }
}

/// Everything the screens show of the open game, worked out from what is held:
/// the game, the board as drawn, and the move being composed.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub view: GameView,
    pub drawn: Drawn,
    pub viewer: Option<PlayerId>,
    /// The seat the player composes for; none while they are playing no seat.
    pub key: Option<CompositionKey>,
    /// That seat's composition, or an empty one.
    pub composition: Composition,
}

impl Screen {
    pub fn new(
        view: &GameView,
        viewer: Option<&PlayerId>,
        choice: Option<&SeatChoice>,
        playback: Option<&Playback>,
        compositions: &HashMap<CompositionKey, Composition>,
    ) -> Self {
        let drawn = Drawn::new(view, playback);
        let key = current_key(view, viewer, choice);
        let composition = key
            .as_ref()
            .and_then(|key| live_composition(view, &drawn.board, key, compositions))
            .unwrap_or_default();
        Self {
            view: view.clone(),
            drawn,
            viewer: viewer.cloned(),
            key,
            composition,
        }
    }

    /// The rack the player composes from.
    pub fn rack(&self) -> Option<&Rack> {
        visible_rack(&self.view, self.key.as_ref()?.seat)
    }

    /// The seats this player is playing, in turn order.
    pub fn own_seats(&self) -> Vec<u8> {
        seats_played_by(&self.view, self.viewer.as_ref())
    }

    /// Whether the player may take tiles back and move the cursor: whenever
    /// they are in a game in play, on turn or not.
    pub fn can_compose(&self) -> bool {
        self.view.status == GameStatus::Active && self.rack().is_some()
    }

    /// Whether the player may put tiles on the board. Not while moves are
    /// still being drawn, so nobody stages against a past board.
    pub fn can_stage(&self) -> bool {
        self.can_compose() && !self.drawn.behind && !self.composition.is_exchanging()
    }

    /// Whether the seat the player composes for may take its turn now.
    pub fn is_on_turn(&self) -> bool {
        self.can_compose()
            && !self.drawn.behind
            && self
                .key
                .as_ref()
                .is_some_and(|key| key.seat == self.view.current_seat)
    }

    /// The game's status as drawn: a game that has finished is still being
    /// played until its last move is on the board.
    pub fn status(&self) -> GameStatus {
        match self.view.status {
            GameStatus::Finished if !self.drawn.result_is_due(&self.view) => GameStatus::Active,
            status => status,
        }
    }
}

/// The seats that won a finished game: the one the server names, or, where it
/// names none, those still playing that share the highest score (GAME-15).
pub fn winners(view: &GameView) -> Vec<u8> {
    if view.status != GameStatus::Finished {
        return Vec::new();
    }
    if let Some(winner) = view.winner_seat {
        return vec![winner];
    }
    let playing: Vec<(u8, i32)> = view
        .seats
        .iter()
        .filter_map(|seat| match seat.state {
            SeatState::Playing { score, .. } => Some((seat.number, score)),
            _ => None,
        })
        .collect();
    let best = playing.iter().map(|(_, score)| *score).max();
    playing
        .into_iter()
        .filter(|(_, score)| Some(*score) == best)
        .map(|(seat, _)| seat)
        .collect()
}

#[cfg(test)]
pub mod test_views {
    //! Games for the tables here and in the screens' own tests.

    use super::*;
    use game_wire::{PlayerRef, SeatId, SeatView, Variant};
    use rules_shared::{FilledCell, Letter};

    pub const ALICE: &str = "alice";

    pub fn player(id: &str) -> PlayerId {
        PlayerId(id.to_string())
    }

    pub fn letter(c: char) -> Letter {
        Letter::from(c)
    }

    pub fn rack(letters: &str, blanks: u8) -> Rack {
        let mut rack = Rack {
            blanks,
            ..Rack::default()
        };
        for c in letters.chars() {
            rack.counts[usize::from(letter(c).0)] += 1;
        }
        rack
    }

    pub fn playing(number: u8, holder: &str, rack: SeatRack) -> SeatView {
        SeatView {
            id: SeatId(u32::from(number) + 1),
            number,
            player: Some(player(holder)),
            state: SeatState::Playing { rack, score: 0 },
        }
    }

    /// A game in play: Alice holds seat 0 with C, A, T, E, E and a blank, and
    /// a bot holds seat 1. Alice is on turn.
    pub fn view(id: &str, version: i64) -> GameView {
        let variant = Variant::new("official").expect("the default edition");
        let rules = variant.rules();
        GameView {
            game_id: GameId(id.to_string()),
            version,
            turn: 1,
            status: GameStatus::Active,
            creator: player(ALICE),
            language: rules.language.to_string(),
            board_layout: String::new(),
            board: BoardState::new(&rules),
            variant,
            current_seat: 0,
            winner_seat: None,
            final_bonus: None,
            bag_count: 80,
            move_time_limit_seconds: 60,
            turn_started_at: 0,
            seats: vec![
                playing(0, ALICE, SeatRack::Visible(rack("CATEE", 1))),
                playing(1, "bot", SeatRack::Hidden(7)),
            ],
            moves: Vec::new(),
            messages: Vec::new(),
            players: [ALICE, "bot"]
                .iter()
                .map(|name| PlayerRef {
                    id: player(name),
                    display_name: name.to_string(),
                    current_rating: Some(1500.0),
                })
                .collect(),
        }
    }

    pub fn record(seat: u8, kind: MoveKind, score_delta: i32) -> MoveRecord {
        MoveRecord {
            number: 0,
            seat,
            kind,
            main_word: None,
            score_delta,
            positions: Vec::new(),
            elapsed_us: None,
        }
    }

    /// Plays a word along a row, on the board, in the history and in the
    /// score, as the server does.
    pub fn place(view: &mut GameView, seat: u8, x: u8, y: u8, word: &str, score: i32) {
        let mut played = record(seat, MoveKind::Place, score);
        played.main_word = Some(word.to_string());
        for (offset, c) in word.chars().enumerate() {
            let position = Position::new(x + offset as u8, y);
            view.board.set(
                position,
                BoardCell::Filled(FilledCell {
                    letter: letter(c),
                    is_blank: false,
                }),
            );
            played.positions.push(position);
        }
        add(view, played);
    }

    pub fn add(view: &mut GameView, record: MoveRecord) {
        if let Some(seat) = view.seats.iter_mut().find(|s| s.number == record.seat)
            && let SeatState::Playing { score, .. } = &mut seat.state
        {
            *score += record.score_delta;
        }
        view.moves.push(record);
        view.version += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::test_views::*;
    use super::*;

    fn id(name: &str) -> GameId {
        GameId(name.to_string())
    }

    fn staged(cell: usize, tile: Tile) -> StagedTile {
        StagedTile {
            cell,
            rack_tile_id: 0,
            tile,
        }
    }

    fn word(tiles: &[(usize, char)]) -> Composition {
        Composition {
            staged: tiles
                .iter()
                .map(|(cell, c)| staged(*cell, Tile::Letter(letter(*c))))
                .collect(),
            ..Composition::default()
        }
    }

    #[test]
    fn only_a_newer_state_of_the_selected_game_replaces_the_one_held() {
        let (a, b) = (id("a"), id("b"));
        let a5 = view("a", 5);
        for (name, selected, held, incoming, applies) in [
            ("nothing held", Some(&a), None, view("a", 1), true),
            ("one newer", Some(&a), Some(&a5), view("a", 6), true),
            (
                "a reconnect that missed three",
                Some(&a),
                Some(&a5),
                view("a", 8),
                true,
            ),
            (
                "the same one again",
                Some(&a),
                Some(&a5),
                view("a", 5),
                false,
            ),
            ("an older one", Some(&a), Some(&a5), view("a", 4), false),
            (
                "the game just selected",
                Some(&b),
                Some(&a5),
                view("b", 2),
                true,
            ),
            (
                "a late answer for the game left",
                Some(&b),
                Some(&a5),
                view("a", 9),
                false,
            ),
            ("nothing selected", None, Some(&a5), view("a", 6), false),
        ] {
            assert_eq!(
                should_apply_update(selected, held, &incoming),
                applies,
                "{name}"
            );
        }
        // A newer state may have fewer moves, as an undo will.
        let mut nine_moves = view("a", 5);
        nine_moves.moves = vec![record(0, MoveKind::Pass, 0); 9];
        let mut eight_moves = view("a", 6);
        eight_moves.moves = vec![record(0, MoveKind::Pass, 0); 8];
        assert!(should_apply_update(
            Some(&a),
            Some(&nine_moves),
            &eight_moves
        ));
    }

    #[test]
    fn the_key_names_the_selected_game_and_the_acting_seat() {
        let (a, b) = (id("a"), id("b"));
        let alice = player(ALICE);
        let key_of =
            |selected, held, viewer| current_key(current_view(selected, held)?, viewer, None);
        let one = view("a", 1);
        let mut third = one.clone();
        third.seats[0].number = 3;
        let mut creator_only = one.clone();
        creator_only.seats[0].player = Some(player("carol"));
        let mut two = one.clone();
        two.seats
            .push(playing(2, ALICE, SeatRack::Visible(rack("DOG", 0))));
        two.current_seat = 2;
        for (name, selected, held, seat) in [
            ("nothing selected", None, Some(&one), None),
            ("selected, not loaded", Some(&a), None, None),
            ("another game held", Some(&b), Some(&one), None),
            ("seat 0", Some(&a), Some(&one), Some(0)),
            ("seat 3", Some(&a), Some(&third), Some(3)),
            (
                "a creator with no seat",
                Some(&a),
                Some(&creator_only),
                None,
            ),
            ("two seats", Some(&a), Some(&two), Some(2)),
        ] {
            let key = key_of(selected, held, Some(&alice));
            assert_eq!(key.as_ref().map(|k| k.seat), seat, "{name}");
            assert!(key.is_none_or(|k| k.game == a), "{name}");
        }
        assert_eq!(key_of(Some(&a), Some(&one), None), None, "signed out");
    }

    #[test]
    fn a_player_with_two_seats_acts_for_the_next_one_until_they_pick() {
        let alice = player(ALICE);
        let mut game = view("a", 1);
        game.seats
            .push(playing(2, ALICE, SeatRack::Visible(rack("DOG", 0))));
        let acting =
            |game: &GameView, choice: Option<&SeatChoice>| acting_seat(game, Some(&alice), choice);
        for (on_turn, seat) in [(0, 0), (1, 2), (2, 2)] {
            game.current_seat = on_turn;
            assert_eq!(acting(&game, None), Some(seat), "seat {on_turn} on turn");
        }
        // Past the last of theirs, it comes round to the first.
        game.seats.push(playing(3, "bot", SeatRack::Hidden(7)));
        game.current_seat = 3;
        assert_eq!(acting(&game, None), Some(0));

        // The bot in seat 1 is on turn, and Alice picks seat 0 over seat 2.
        game.current_seat = 1;
        let picked = SeatChoice {
            game: id("a"),
            seat: 0,
            moves: 0,
            on_turn: 1,
            own: vec![0, 2],
        };
        assert_eq!(acting(&game, Some(&picked)), Some(0));
        // The bot plays and the turn reaches seat 2: the pick is over.
        game.moves.push(record(1, MoveKind::Pass, 0));
        game.current_seat = 2;
        assert_eq!(acting(&game, Some(&picked)), Some(2));
        // And stays over once seat 2 has played too.
        game.moves.push(record(2, MoveKind::Pass, 0));
        game.current_seat = 3;
        game.moves.push(record(3, MoveKind::Pass, 0));
        game.current_seat = 1;
        assert_eq!(acting(&game, Some(&picked)), Some(2));

        // Between two seats of other players it holds.
        let mut waiting = view("a", 1);
        waiting.seats = vec![
            playing(0, "bot", SeatRack::Hidden(7)),
            playing(1, "carol", SeatRack::Hidden(7)),
            playing(2, ALICE, SeatRack::Visible(rack("DOG", 0))),
            playing(3, ALICE, SeatRack::Visible(rack("CAT", 0))),
        ];
        let picked = SeatChoice {
            seat: 3,
            on_turn: 0,
            own: vec![2, 3],
            ..picked
        };
        waiting.moves.push(record(0, MoveKind::Pass, 0));
        waiting.current_seat = 1;
        assert_eq!(acting(&waiting, Some(&picked)), Some(3));
        // A resignation out of turn moves no turn, so a pick made on her own
        // turn stands until she has played it and it comes round again.
        let mut own_turn = waiting.clone();
        own_turn.moves.clear();
        own_turn.current_seat = 2;
        let on_her_turn = SeatChoice {
            on_turn: 2,
            ..picked.clone()
        };
        own_turn.moves.push(record(1, MoveKind::Resign, 0));
        assert_eq!(acting(&own_turn, Some(&on_her_turn)), Some(3));
        own_turn.moves.push(record(2, MoveKind::Pass, 0));
        own_turn.current_seat = 3;
        own_turn.moves.push(record(3, MoveKind::Pass, 0));
        own_turn.current_seat = 0;
        assert_eq!(acting(&own_turn, Some(&on_her_turn)), Some(2));
        // A seat of hers that ended the pick by resigning ended it for good.
        let mut resigned = waiting.clone();
        resigned.seats[0] = playing(0, ALICE, SeatRack::Visible(rack("CAT", 0)));
        resigned.seats.push(playing(4, "dave", SeatRack::Hidden(7)));
        let before = SeatChoice {
            moves: 1,
            on_turn: 4,
            own: vec![0, 2, 3],
            ..picked.clone()
        };
        resigned.moves.push(record(4, MoveKind::Pass, 0));
        resigned.current_seat = 0;
        assert_eq!(acting(&resigned, Some(&before)), Some(0));
        resigned.moves.push(record(0, MoveKind::Resign, 0));
        resigned.seats[0].state = SeatState::Departed {
            score: 0,
            how: game_wire::Departure::Resigned,
        };
        resigned.current_seat = 1;
        assert_eq!(acting(&resigned, Some(&before)), Some(2));
        // Neither another game's pick nor a seat that has left counts.
        let elsewhere = SeatChoice {
            game: id("b"),
            ..picked.clone()
        };
        assert_eq!(acting(&waiting, Some(&elsewhere)), Some(2));
        waiting.seats[3].state = SeatState::Departed {
            score: 0,
            how: game_wire::Departure::Resigned,
        };
        assert_eq!(acting(&waiting, Some(&picked)), Some(2));
    }

    #[test]
    fn a_composition_lives_while_its_game_cells_and_tiles_do() {
        let key = CompositionKey {
            game: id("a"),
            seat: 0,
        };
        let cat = word(&[(112, 'C'), (113, 'A')]);
        let fits = |change: &dyn Fn(&mut GameView), composition: &Composition| {
            let mut game = view("a", 1);
            change(&mut game);
            composition_fits(&game, &game.board, &key, composition)
        };
        type Change = Box<dyn Fn(&mut GameView)>;
        let played_at = |x: u8, y: u8| -> Change { Box::new(move |g| place(g, 1, x, y, "Q", 10)) };
        let status = |status: GameStatus| -> Change { Box::new(move |g| g.status = status) };
        let alices_rack = |letters: &'static str, blanks: u8| -> Change {
            Box::new(move |g| {
                g.seats[0] = playing(0, ALICE, SeatRack::Visible(rack(letters, blanks)));
            })
        };
        for (name, change, live) in [
            ("on turn", Box::new(|_: &mut GameView| {}) as Change, true),
            (
                "off turn",
                Box::new(|g: &mut GameView| g.current_seat = 1),
                true,
            ),
            ("a chat", Box::new(|g: &mut GameView| g.version += 1), true),
            ("waiting", status(GameStatus::Waiting), false),
            ("finished", status(GameStatus::Finished), false),
            ("aborted", status(GameStatus::Aborted), false),
            ("a tile in its first square", played_at(7, 7), false),
            ("a tile in its last square", played_at(8, 7), false),
            ("a tile beside it", played_at(9, 7), true),
            ("a tile far away", played_at(0, 0), true),
            ("a letter gone from the rack", alices_rack("CTEE", 1), false),
            ("another letter gone", alices_rack("CAE", 0), true),
            (
                "the seat has left",
                Box::new(|g: &mut GameView| {
                    g.seats[0].state = SeatState::Departed {
                        score: 0,
                        how: game_wire::Departure::Resigned,
                    };
                }),
                false,
            ),
            (
                "another game's state",
                Box::new(|g: &mut GameView| g.game_id = GameId("b".into())),
                false,
            ),
        ] {
            assert_eq!(fits(&*change, &cat), live, "{name}");
        }

        let blank_as_e = Composition {
            staged: vec![staged(
                112,
                Tile::Blank {
                    acting_as: Some(letter('E')),
                },
            )],
            ..Composition::default()
        };
        let exchanging = Composition {
            exchange: Some(vec![(0, Tile::Letter(letter('A')))]),
            ..Composition::default()
        };
        let two_es = word(&[(112, 'E'), (113, 'E')]);
        let one_e = word(&[(112, 'E')]);
        for (name, composition, letters, blanks, live) in [
            ("two Es staged, two held", &two_es, "EE", 0, true),
            ("two Es staged, one held", &two_es, "E", 1, false),
            ("one E staged, one of two gone", &one_e, "E", 0, true),
            ("a blank as E, the blank held", &blank_as_e, "", 1, true),
            ("a blank as E, only an E held", &blank_as_e, "E", 0, false),
            ("exchanging a tile still held", &exchanging, "A", 0, true),
            ("exchanging a tile now gone", &exchanging, "B", 0, false),
        ] {
            assert_eq!(
                fits(&*alices_rack(letters, blanks), composition),
                live,
                "{name}"
            );
        }
    }

    #[test]
    fn each_seat_and_game_keeps_its_own_composition() {
        let game = view("a", 1);
        let key = |name: &str, seat| CompositionKey {
            game: id(name),
            seat,
        };
        let mut held = HashMap::from([
            (key("a", 0), word(&[(112, 'C')])),
            (key("b", 0), word(&[(0, 'Q')])),
        ]);
        let live = |held: &HashMap<_, _>, key| live_composition(&game, &game.board, &key, held);
        assert_eq!(live(&held, key("a", 0)), Some(word(&[(112, 'C')])));
        assert_eq!(
            live(&held, key("b", 0)),
            None,
            "not while another game is open"
        );
        assert_eq!(live(&held, key("a", 1)), None, "not for another seat");

        // Its square is taken: dropped for good, and the other game's is kept.
        let mut taken = game.clone();
        place(&mut taken, 1, 7, 7, "Q", 10);
        drop_ended(&taken, &taken.board, &mut held);
        assert_eq!(held.keys().collect::<Vec<_>>(), vec![&key("b", 0)]);
    }

    #[test]
    fn a_cursor_on_a_square_since_filled_is_dropped() {
        let mut game = view("a", 1);
        place(&mut game, 1, 7, 7, "Q", 10);
        let key = CompositionKey {
            game: id("a"),
            seat: 0,
        };
        for (cell, kept) in [(112, None), (113, Some(113))] {
            let composition = Composition {
                cursor: Some(cell),
                ..Composition::default()
            };
            let held = HashMap::from([(key.clone(), composition)]);
            let live = live_composition(&game, &game.board, &key, &held).expect("still fits");
            assert_eq!(live.cursor, kept);
        }
    }

    #[test]
    fn playback_steps_one_move_at_a_time_within_the_cap() {
        let with = |total: usize, own: Option<usize>| {
            let mut game = view("a", 1);
            game.moves = (0..total)
                .map(|n| record(u8::from(own != Some(n)), MoveKind::Pass, 0))
                .collect();
            game
        };
        for (name, shown, total, own, fresh, after) in [
            ("one more", 5, 6, None, false, 5),
            ("three more", 5, 8, None, false, 5),
            ("exactly the cap waits", 5, 15, None, false, 5),
            ("one over the cap jumps one", 5, 16, None, false, 6),
            ("more while behind", 6, 10, None, false, 6),
            ("nothing new", 6, 8, None, false, 6),
            ("a new socket", 5, 8, None, true, 8),
            ("fewer than shown", 8, 7, None, false, 7),
            ("the player's own", 5, 6, Some(5), false, 6),
            ("their own, then two more", 5, 8, Some(5), false, 6),
            (
                "one still waiting before their own",
                5,
                7,
                Some(6),
                false,
                7,
            ),
            ("their own, already drawn", 5, 7, Some(2), false, 5),
            ("no moves", 0, 0, None, false, 0),
        ] {
            let held = Playback {
                game: id("a"),
                shown,
            };
            let game = with(total, own);
            let next = Playback::after(Some(&held), &game, &[0], fresh);
            assert_eq!(next.shown, after, "{name}");
            assert_eq!(next.is_behind(&game), after < total, "{name}");
        }
        assert_eq!(
            Playback::after(None, &with(4, None), &[0], false).shown,
            4,
            "selected"
        );
        let other = Playback {
            game: id("b"),
            shown: 1,
        };
        assert_eq!(
            Playback::after(Some(&other), &with(4, None), &[0], false).shown,
            4
        );
        let mut aborted = with(4, None);
        aborted.status = GameStatus::Aborted;
        let one = Playback {
            game: id("a"),
            shown: 1,
        };
        assert_eq!(
            Playback::after(Some(&one), &aborted, &[0], false).shown,
            4,
            "aborted"
        );
    }

    #[test]
    fn the_board_and_scores_are_those_of_the_moves_shown() {
        let mut game = view("a", 1);
        let bare = game.board;
        place(&mut game, 0, 7, 7, "CAT", 10);
        let after_cat = game.board;
        place(&mut game, 1, 10, 7, "S", 6);
        add(&mut game, record(0, MoveKind::Pass, 0));
        add(&mut game, record(1, MoveKind::RackAdjustment, -9));
        game.status = GameStatus::Finished;
        game.winner_seat = Some(0);

        let cat: Vec<_> = (7..10).map(|x| Position::new(x, 7)).collect();
        let s = [Position::new(10, 7)];
        for (shown, board, scores, marked, on_turn) in [
            (0, bare, [0, 0], &[][..], 0),
            (1, after_cat, [10, 0], &cat[..], 1),
            (2, game.board, [10, 6], &s[..], 0),
            (3, game.board, [10, 6], &[][..], 0),
            (4, game.board, [10, -3], &[][..], 0),
        ] {
            let playback = Playback {
                game: id("a"),
                shown,
            };
            let drawn = Drawn::new(&game, Some(&playback));
            assert_eq!(drawn.board, board, "the board after {shown}");
            let drawn_scores = [0, 1].map(|seat| drawn.score(&game, seat).unwrap());
            assert_eq!(drawn_scores, scores, "the scores after {shown}");
            assert_eq!(drawn.just_played(&game), marked, "the mark after {shown}");
            assert_eq!(drawn.seat_on_turn, on_turn, "the turn after {shown}");
            assert_eq!(drawn.behind, shown < 4);
            assert_eq!(drawn.result_is_due(&game), shown == 4);
        }
        // With no playback, or another game's, everything is drawn.
        assert_eq!(Drawn::new(&game, None).board, game.board);
    }

    #[test]
    fn a_seat_leaving_keeps_the_mark_and_an_abort_shows_at_once() {
        let mut game = view("a", 1);
        place(&mut game, 0, 7, 7, "CAT", 10);
        add(&mut game, record(1, MoveKind::Resign, 0));
        let drawn = Drawn::new(&game, None);
        assert_eq!(drawn.just_played(&game).len(), 3);
        assert_eq!(
            drawn.last_turn(&game).map(|m| m.kind),
            Some(MoveKind::Resign)
        );
        game.status = GameStatus::Aborted;
        assert!(drawn.result_is_due(&game));
    }

    #[test]
    fn a_game_with_no_named_winner_is_tied_between_the_best_still_playing() {
        let mut game = view("a", 1);
        let mut third = playing(2, "carol", SeatRack::Hidden(0));
        third.state = SeatState::Departed {
            score: 90,
            how: game_wire::Departure::Resigned,
        };
        game.seats.push(third);
        for (seat, points) in [(0, 40), (1, 40)] {
            add(&mut game, record(seat, MoveKind::Place, points));
        }
        assert!(winners(&game).is_empty(), "still in play");
        game.status = GameStatus::Finished;
        assert_eq!(winners(&game), vec![0, 1]);
        game.winner_seat = Some(1);
        assert_eq!(winners(&game), vec![1]);
    }

    #[test]
    fn a_step_draws_one_move_and_a_rack_adjustment_is_one() {
        let mut game = view("a", 1);
        for (seat, kind) in [
            (0, MoveKind::Pass),
            (1, MoveKind::Place),
            (0, MoveKind::RackAdjustment),
            (1, MoveKind::RackAdjustment),
        ] {
            add(&mut game, record(seat, kind, 0));
        }
        let mut playback = Playback {
            game: id("a"),
            shown: 0,
        };
        for shown in 1..=4 {
            assert!(playback.step(&game));
            assert_eq!(playback.shown, shown);
        }
        assert!(!playback.step(&game), "nothing left to draw");
        let mut other = Playback {
            game: id("b"),
            shown: 0,
        };
        assert!(!other.step(&game), "another game's");
    }

    /// What a player may do, by whose turn it is, how far the drawing has got
    /// and what they are part way through.
    #[test]
    fn a_screen_says_what_the_player_may_do() {
        let alice = player(ALICE);
        let mut on_turn = view("a", 1);
        add(&mut on_turn, record(1, MoveKind::Pass, 0));
        let mut off_turn = on_turn.clone();
        off_turn.current_seat = 1;
        let mut finished = on_turn.clone();
        finished.status = GameStatus::Finished;
        let mut waiting = view("a", 1);
        waiting.status = GameStatus::Waiting;
        let exchanging = Composition {
            exchange: Some(vec![]),
            ..Composition::default()
        };
        let none = Composition::default();
        let (all, behind) = (1, 0);
        // compose, stage, take a turn; the status shown
        for (name, game, shown, held, may, status) in [
            (
                "on turn",
                &on_turn,
                all,
                &none,
                [true, true, true],
                GameStatus::Active,
            ),
            (
                "off turn",
                &off_turn,
                all,
                &none,
                [true, true, false],
                GameStatus::Active,
            ),
            (
                "behind",
                &on_turn,
                behind,
                &none,
                [true, false, false],
                GameStatus::Active,
            ),
            (
                "exchanging",
                &on_turn,
                all,
                &exchanging,
                [true, false, true],
                GameStatus::Active,
            ),
            (
                "finished",
                &finished,
                all,
                &none,
                [false, false, false],
                GameStatus::Finished,
            ),
            (
                "finished, its last move to come",
                &finished,
                behind,
                &none,
                [false, false, false],
                GameStatus::Active,
            ),
            (
                "waiting",
                &waiting,
                all,
                &none,
                [false, false, false],
                GameStatus::Waiting,
            ),
        ] {
            let playback = Playback {
                game: id("a"),
                shown,
            };
            let key = CompositionKey {
                game: id("a"),
                seat: 0,
            };
            let compositions = HashMap::from([(key, held.clone())]);
            let screen = Screen::new(game, Some(&alice), None, Some(&playback), &compositions);
            assert_eq!(
                [
                    screen.can_compose(),
                    screen.can_stage(),
                    screen.is_on_turn()
                ],
                may,
                "{name}"
            );
            assert_eq!(screen.status(), status, "{name}");
        }
        let stranger = Screen::new(
            &on_turn,
            Some(&player("carol")),
            None,
            None,
            &HashMap::new(),
        );
        assert!(!stranger.can_compose());
        assert_eq!(stranger.rack(), None);
    }
}
