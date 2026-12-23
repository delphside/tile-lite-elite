//! Composing a move: what each click, key and drag does to a [`Composition`],
//! and the move it would play.
//!
//! Every function here takes the board as drawn and changes only the
//! composition it is given. Whether the player may compose at all is the
//! caller's question.

use std::collections::BTreeSet;

use rules_shared::{
    Alphabet, BoardCell, BoardState, Direction, Letter, MoveCandidate, Position, Rack,
    TieredDictionary, Tile, TilePlacement, VariantRules,
};

use crate::state::{Composition, StagedTile};

const WIDTH: usize = BoardState::WIDTH;
const HEIGHT: usize = BoardState::HEIGHT;

/// One tile of a rack, as the screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RackTile {
    /// Its place in the rack in alphabet order, blanks last.
    pub id: usize,
    pub tile: Tile,
    /// It is on the board, staged.
    pub is_used: bool,
}

/// What a legal or illegal arrangement says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovePreview {
    pub is_legal: bool,
    pub headline: String,
    pub detail: String,
    /// `None` for an illegal arrangement, which has no score to speak of.
    pub score: Option<i16>,
}

/// What a tile shows on its face: a blank in lower case once it has a letter.
pub fn tile_text(tile: Tile, alphabet: &Alphabet) -> String {
    let text = |letter| {
        alphabet
            .to_grapheme(letter)
            .map_or_else(|| "?".to_string(), |grapheme| grapheme.to_string())
    };
    match tile {
        Tile::Letter(letter) => text(letter),
        Tile::Blank {
            acting_as: Some(letter),
        } => text(letter).to_lowercase(),
        Tile::Blank { acting_as: None } => "?".to_string(),
    }
}

/// The points on a tile's face. A blank has none, whatever it stands for.
pub fn tile_value(tile: Tile, rules: &VariantRules) -> u8 {
    match tile {
        Tile::Letter(letter) => rules
            .letter_values
            .get(usize::from(letter.0))
            .copied()
            .unwrap_or(0),
        Tile::Blank { .. } => 0,
    }
}

/// The tiles of a rack in alphabet order, those staged marked as used.
pub fn rack_tiles(rack: &Rack, staged: &[StagedTile]) -> Vec<RackTile> {
    placed(rack, staged)
        .into_iter()
        .enumerate()
        .map(|(id, (tile, cell))| RackTile {
            id,
            tile,
            is_used: cell.is_some(),
        })
        .collect()
}

/// The tiles of a rack, in alphabet order.
fn in_alphabet_order(rack: &Rack) -> Vec<Tile> {
    let letters = rack.counts.iter().enumerate().flat_map(|(index, count)| {
        std::iter::repeat_n(Tile::Letter(Letter(index as u8)), usize::from(*count))
    });
    let blanks = std::iter::repeat_n(Tile::Blank { acting_as: None }, usize::from(rack.blanks));
    letters.chain(blanks).collect()
}

/// Which of a rack's tiles each pick is, by its place when it was picked and
/// what it was. The rack may have changed since, which moves the places along,
/// so it is by place first and then by what it is.
fn find_picked(tiles: &[Tile], picks: &[(usize, Tile)]) -> Vec<Option<usize>> {
    let mut is_taken = vec![false; tiles.len()];
    let mut places: Vec<Option<usize>> = picks
        .iter()
        .map(|(place, tile)| {
            let is_there = tiles
                .get(*place)
                .is_some_and(|held| same_tile(*held, *tile));
            (is_there && !std::mem::replace(&mut is_taken[*place], true)).then_some(*place)
        })
        .collect();
    for (found, (_, tile)) in places.iter_mut().zip(picks) {
        if found.is_none() {
            *found = (0..tiles.len()).find(|at| !is_taken[*at] && same_tile(tiles[*at], *tile));
            if let Some(at) = *found {
                is_taken[at] = true;
            }
        }
    }
    places
}

/// Each tile of a rack in alphabet order, with the square it is staged on.
fn placed(rack: &Rack, staged: &[StagedTile]) -> Vec<(Tile, Option<usize>)> {
    let tiles = in_alphabet_order(rack);
    let picks: Vec<_> = staged
        .iter()
        .map(|staged| (staged.rack_tile_id, staged.tile))
        .collect();
    let places = find_picked(&tiles, &picks);
    let mut tiles: Vec<_> = tiles.into_iter().map(|tile| (tile, None)).collect();
    for (place, staged) in places.into_iter().zip(staged) {
        if let Some(place) = place {
            tiles[place].1 = Some(staged.cell);
        }
    }
    tiles
}

/// The same tile of a rack: a blank is a blank, whatever it stands for.
fn same_tile(a: Tile, b: Tile) -> bool {
    match (a, b) {
        (Tile::Letter(a), Tile::Letter(b)) => a == b,
        (Tile::Blank { .. }, Tile::Blank { .. }) => true,
        _ => false,
    }
}

impl Composition {
    fn staged_at(&self, cell: usize) -> Option<&StagedTile> {
        self.staged.iter().find(|staged| staged.cell == cell)
    }

    fn is_free(&self, board: &BoardState, cell: usize) -> bool {
        cell < WIDTH * HEIGHT && !is_filled(board, cell) && self.staged_at(cell).is_none()
    }

    /// Puts a rack tile on an empty square and moves the cursor along. A blank
    /// takes `letter` when the player has said it by typing it.
    pub fn stage(
        &mut self,
        board: &BoardState,
        cell: usize,
        tile: &RackTile,
        letter: Option<Letter>,
    ) {
        if tile.is_used || !self.is_free(board, cell) {
            return;
        }
        self.staged.push(StagedTile {
            cell,
            rack_tile_id: tile.id,
            tile: match tile.tile {
                Tile::Blank { .. } => Tile::Blank { acting_as: letter },
                letter => letter,
            },
        });
        let direction = self.reading_direction(board, Some(cell));
        self.cursor = Some(self.next_free(board, cell, direction).unwrap_or(cell));
    }

    /// Types a letter at the cursor: with that letter's tile, or with a blank
    /// standing for it.
    pub fn type_letter(&mut self, board: &BoardState, rack: &Rack, letter: Letter) {
        let Some(cell) = self.cursor else { return };
        let tiles = rack_tiles(rack, &self.staged);
        let free = |wanted: Tile| {
            tiles
                .iter()
                .find(|tile| !tile.is_used && same_tile(tile.tile, wanted))
        };
        if let Some(tile) =
            free(Tile::Letter(letter)).or_else(|| free(Tile::Blank { acting_as: None }))
        {
            self.stage(board, cell, tile, Some(letter));
        }
    }

    /// A click on a rack tile: puts it at the cursor, or takes it back if it
    /// is on the board.
    pub fn click_rack_tile(&mut self, board: &BoardState, rack: &Rack, id: usize) {
        if let Some((_, Some(cell))) = placed(rack, &self.staged).get(id).copied() {
            self.take_back(cell);
            return;
        }
        if let Some(cell) = self.cursor {
            self.drop_rack_tile(board, rack, id, cell);
        }
    }

    /// Puts the rack tile with this id on a square, if both are free.
    pub fn drop_rack_tile(&mut self, board: &BoardState, rack: &Rack, id: usize, cell: usize) {
        if let Some(tile) = rack_tiles(rack, &self.staged).get(id) {
            self.stage(board, cell, tile, None);
        }
    }

    /// Moves a staged tile to another square, keeping a blank's letter.
    pub fn move_staged(&mut self, board: &BoardState, from: usize, to: usize) {
        if !self.is_free(board, to) {
            return;
        }
        if let Some(staged) = self.staged.iter_mut().find(|staged| staged.cell == from) {
            staged.cell = to;
        }
    }

    /// Takes a staged tile back and leaves the cursor on its square, ready for
    /// another.
    pub fn take_back(&mut self, cell: usize) {
        self.staged.retain(|staged| staged.cell != cell);
        self.cursor = Some(cell);
    }

    /// Takes every staged tile back.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Backspace: takes back the tile under the cursor, or else steps back to
    /// the square before it and takes back what is there.
    pub fn backspace(&mut self, board: &BoardState) {
        let Some(cursor) = self.cursor else { return };
        let target = if self.staged_at(cursor).is_some() {
            Some(cursor)
        } else {
            let direction = self.reading_direction(board, Some(cursor));
            walk(cursor, |cell| step(cell, direction, false)).find(|cell| !is_filled(board, *cell))
        };
        if let Some(target) = target {
            self.take_back(target);
        }
    }

    /// Delete: takes back the tile under the cursor and leaves the cursor.
    pub fn delete(&mut self) {
        if let Some(cursor) = self.cursor {
            self.staged.retain(|staged| staged.cell != cursor);
        }
    }

    /// Puts the cursor on a square, unless it holds a played tile.
    pub fn select(&mut self, board: &BoardState, cell: usize) {
        if !is_filled(board, cell) {
            self.cursor = Some(cell);
        }
    }

    /// An arrow key: to the next free square that way, round the edge if need
    /// be. With `onto_occupied` it takes exactly one step, whatever is there.
    pub fn move_cursor(
        &mut self,
        board: &BoardState,
        direction: Direction,
        forward: bool,
        onto_occupied: bool,
    ) {
        let Some(cursor) = self.cursor else { return };
        let line = match direction {
            Direction::Horizontal => WIDTH,
            Direction::Vertical => HEIGHT,
        };
        let next = walk(cursor, |cell| Some(step_round(cell, direction, forward)))
            .take(line - 1)
            .find(|cell| onto_occupied || self.is_free(board, *cell));
        if next.is_some() {
            self.cursor = next;
        }
    }

    /// Turns the word the other way, while one tile is staged and it could
    /// read either way. The cursor follows.
    pub fn turn(&mut self, board: &BoardState) {
        let [only] = self.staged.as_slice() else {
            return;
        };
        let anchor = only.cell;
        let direction = match self.reading_direction(board, self.cursor) {
            Direction::Horizontal => Direction::Vertical,
            Direction::Vertical => Direction::Horizontal,
        };
        self.direction = Some(direction);
        self.cursor = self.next_free(board, anchor, direction);
    }

    /// Says what the first undecided blank stands for.
    pub fn name_blank(&mut self, letter: Letter) {
        if let Some(staged) = self
            .staged
            .iter_mut()
            .find(|staged| staged.tile == Tile::Blank { acting_as: None })
        {
            staged.tile = Tile::Blank {
                acting_as: Some(letter),
            };
        }
    }

    /// Starts choosing tiles to exchange. A turn is a play or an exchange, so
    /// staged tiles go back.
    pub fn start_exchange(&mut self) {
        self.clear();
        self.exchange = Some(Default::default());
    }

    /// The places in the rack of the tiles chosen to exchange.
    pub fn chosen(&self, rack: &Rack) -> BTreeSet<usize> {
        let picks: Vec<_> = self.exchange.iter().flatten().copied().collect();
        find_picked(&in_alphabet_order(rack), &picks)
            .into_iter()
            .flatten()
            .collect()
    }

    /// Adds a rack tile to those to exchange, or takes it out again.
    pub fn toggle_exchange(&mut self, rack: &Rack, id: usize) {
        if !self.is_exchanging() {
            return;
        }
        let tiles = in_alphabet_order(rack);
        let mut chosen = self.chosen(rack);
        if id < tiles.len() && !chosen.remove(&id) {
            chosen.insert(id);
        }
        self.exchange = Some(chosen.into_iter().map(|id| (id, tiles[id])).collect());
    }

    /// Whether the player is choosing tiles to exchange.
    pub fn is_exchanging(&self) -> bool {
        self.exchange.is_some()
    }

    /// The direction the next letter goes in.
    pub fn direction(&self, board: &BoardState) -> Direction {
        self.reading_direction(board, self.cursor)
    }

    /// Which way the staged tiles read. Two or more settle it. One alone goes
    /// by where the cursor is, then the tiles beside it, then the direction
    /// the player set, then across.
    fn reading_direction(&self, board: &BoardState, cursor: Option<usize>) -> Direction {
        match self.staged.as_slice() {
            [] => Direction::Horizontal,
            [only] => {
                if let Some(direction) = cursor.and_then(|cell| shared_line(only.cell, cell)) {
                    return direction;
                }
                let beside = |direction| {
                    [false, true].iter().any(|forward| {
                        step(only.cell, direction, *forward)
                            .is_some_and(|cell| is_filled(board, cell))
                    })
                };
                match (beside(Direction::Horizontal), beside(Direction::Vertical)) {
                    (true, false) => Direction::Horizontal,
                    (false, true) => Direction::Vertical,
                    _ => self.direction.unwrap_or(Direction::Horizontal),
                }
            }
            [first, rest @ ..] => {
                if rest.iter().all(|t| t.cell / WIDTH == first.cell / WIDTH) {
                    Direction::Horizontal
                } else {
                    Direction::Vertical
                }
            }
        }
    }

    fn next_free(&self, board: &BoardState, from: usize, direction: Direction) -> Option<usize> {
        walk(from, |cell| step(cell, direction, true)).find(|cell| self.is_free(board, *cell))
    }

    /// The move the staged tiles make.
    pub fn candidate(&self, board: &BoardState) -> Result<MoveCandidate, String> {
        if self.staged.is_empty() {
            return Err("No tiles are on the board to play.".to_string());
        }
        let direction = self.direction(board);
        let along = |cell: usize| match direction {
            Direction::Horizontal => (cell % WIDTH, cell / WIDTH),
            Direction::Vertical => (cell / WIDTH, cell % WIDTH),
        };
        let mut staged = self.staged.clone();
        staged.sort_by_key(|staged| staged.cell);
        let start = staged[0].cell;
        let (first, line) = along(start);
        if staged.iter().any(|staged| along(staged.cell).1 != line) {
            return Err("The tiles must be in a single row or column.".to_string());
        }
        Ok(MoveCandidate {
            start: position_of(start),
            direction,
            tiles: staged
                .iter()
                .map(|staged| TilePlacement {
                    offset: (along(staged.cell).0 - first) as u8,
                    tile: staged.tile,
                })
                .collect(),
        })
    }

    /// What the staged tiles would score, by the rules the server uses. The
    /// server still decides when the move is played.
    pub fn preview(
        &self,
        board: &BoardState,
        rack: &Rack,
        rules: &VariantRules,
        dictionary: &TieredDictionary,
    ) -> Option<MovePreview> {
        if self.staged.is_empty() {
            return None;
        }
        let illegal = |headline: String, detail: String| MovePreview {
            is_legal: false,
            headline,
            detail,
            score: None,
        };
        let candidate = match self.candidate(board) {
            Ok(candidate) => candidate,
            Err(detail) => return Some(illegal("Cannot play this arrangement".into(), detail)),
        };
        let state = rules_shared::GameState::from_board(*board, rules, dictionary);
        let engine = rules_shared::RulesEngine { rules, dictionary };
        Some(
            match engine.validate_game_move(&state, Some(rack), &candidate) {
                Ok(valid) => {
                    let crosses: Vec<_> = valid
                        .preview
                        .cross_words
                        .iter()
                        .map(|cross| cross.word.clone())
                        .collect();
                    MovePreview {
                        is_legal: true,
                        headline: format!(
                            "{} for {} points",
                            valid.preview.main_word, valid.score.total
                        ),
                        detail: if crosses.is_empty() {
                            String::new()
                        } else {
                            format!("Cross words: {}", crosses.join(", "))
                        },
                        score: Some(valid.score.total),
                    }
                }
                Err(error) => illegal(rules_shared::format_move_error(&error), String::new()),
            },
        )
    }
}

/// The square's place on the board, counted along the rows.
pub fn cell_of(position: Position) -> usize {
    usize::from(position.y) * WIDTH + usize::from(position.x)
}

fn position_of(cell: usize) -> Position {
    Position::new((cell % WIDTH) as u8, (cell / WIDTH) as u8)
}

fn is_filled(board: &BoardState, cell: usize) -> bool {
    matches!(board.cells.get(cell), Some(BoardCell::Filled(_)))
}

/// The squares after `from`, a step at a time.
fn walk(from: usize, step: impl Fn(usize) -> Option<usize>) -> impl Iterator<Item = usize> {
    std::iter::successors(step(from), move |cell| step(*cell))
}

/// The direction of the one line two squares share, if they share just one.
fn shared_line(a: usize, b: usize) -> Option<Direction> {
    match (a % WIDTH == b % WIDTH, a / WIDTH == b / WIDTH) {
        (false, true) => Some(Direction::Horizontal),
        (true, false) => Some(Direction::Vertical),
        _ => None,
    }
}

/// One square along, or `None` off the board.
fn step(cell: usize, direction: Direction, forward: bool) -> Option<usize> {
    let next = step_round(cell, direction, forward);
    ((next > cell) == forward).then_some(next)
}

/// One square along, round to the other side at the edge.
fn step_round(cell: usize, direction: Direction, forward: bool) -> usize {
    let (x, y) = (cell % WIDTH, cell / WIDTH);
    let turn = |at: usize, size: usize| (at + if forward { 1 } else { size - 1 }) % size;
    match direction {
        Direction::Horizontal => y * WIDTH + turn(x, WIDTH),
        Direction::Vertical => turn(y, HEIGHT) * WIDTH + x,
    }
}

// ----- the order a rack is shown in -----------------------------------------

/// The tiles in the player's own order. An order that does not fit the rack,
/// as after a rack has shrunk, is ignored.
pub fn in_order(tiles: &[RackTile], order: Option<&Vec<usize>>) -> Vec<RackTile> {
    match order {
        Some(order) if order.len() == tiles.len() => order
            .iter()
            .filter_map(|index| tiles.get(*index).cloned())
            .collect(),
        _ => tiles.to_vec(),
    }
}

/// Moves one tile to where another is, along with everything between.
pub fn move_in_order(order: &mut Vec<usize>, dragged: usize, target: usize) {
    let place = |id| order.iter().position(|other| *other == id);
    if let (Some(from), Some(to)) = (place(dragged), place(target))
        && from != to
    {
        order.remove(from);
        order.insert(if from < to { to - 1 } else { to }, dragged);
    }
}

#[cfg(target_arch = "wasm32")]
fn random_index_below(bound: usize) -> usize {
    (js_sys::Math::random() * bound as f64) as usize
}

#[cfg(not(target_arch = "wasm32"))]
fn random_index_below(bound: usize) -> usize {
    use rand::Rng;
    rand::thread_rng().gen_range(0..bound)
}

/// Shuffles in place (Fisher and Yates).
pub fn shuffle(order: &mut [usize]) {
    for i in (1..order.len()).rev() {
        order.swap(i, random_index_below(i + 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_views::{letter, rack};
    use Direction::{Horizontal, Vertical};
    use rules_shared::FilledCell;

    fn board(filled: &[usize]) -> BoardState {
        let mut board = BoardState::new(&VariantRules::official());
        for cell in filled {
            board.cells[*cell] = BoardCell::Filled(FilledCell {
                letter: letter('A'),
                is_blank: false,
            });
        }
        board
    }

    fn at(cursor: usize) -> Composition {
        Composition {
            cursor: Some(cursor),
            ..Composition::default()
        }
    }

    fn with_tiles(cells: &[usize]) -> Composition {
        Composition {
            staged: cells
                .iter()
                .enumerate()
                .map(|(id, cell)| StagedTile {
                    cell: *cell,
                    rack_tile_id: id,
                    tile: Tile::Letter(letter('B')),
                })
                .collect(),
            ..Composition::default()
        }
    }

    fn cells(composition: &Composition) -> Vec<usize> {
        composition
            .staged
            .iter()
            .map(|staged| staged.cell)
            .collect()
    }

    fn typed(board: &BoardState, rack: &Rack, from: usize, word: &str) -> Composition {
        let mut composition = at(from);
        for c in word.chars() {
            composition.type_letter(board, rack, letter(c));
        }
        composition
    }

    #[test]
    fn a_tile_is_worth_what_its_edition_says_and_a_blank_nothing() {
        for (rules, grapheme, value) in [
            (VariantRules::official(), "A", 1),
            (VariantRules::official(), "F", 4),
            (VariantRules::official(), "Q", 10),
            (VariantRules::german(), "Ö", 8),
            (VariantRules::spanish(), "RR", 8),
        ] {
            let letter = rules.alphabet.to_letter(grapheme).expect(grapheme);
            let blank = Tile::Blank {
                acting_as: Some(letter),
            };
            assert_eq!(
                tile_value(Tile::Letter(letter), &rules),
                value,
                "{grapheme}"
            );
            assert_eq!(tile_value(blank, &rules), 0, "a blank as {grapheme}");
        }
        let undecided = Tile::Blank { acting_as: None };
        assert_eq!(tile_value(undecided, &VariantRules::official()), 0);
    }

    #[test]
    fn steps_stop_at_the_edge_or_go_round_it() {
        let last = WIDTH * HEIGHT - 1;
        let foot = (HEIGHT - 1) * WIDTH;
        for (from, direction, forward, stops, round) in [
            (0, Horizontal, true, Some(1), 1),
            (0, Vertical, true, Some(WIDTH), WIDTH),
            (0, Horizontal, false, None, WIDTH - 1),
            (0, Vertical, false, None, foot),
            (last, Horizontal, true, None, foot),
            (last, Vertical, true, None, WIDTH - 1),
            (WIDTH, Horizontal, false, None, 2 * WIDTH - 1),
        ] {
            assert_eq!(
                step(from, direction, forward),
                stops,
                "{from} {direction:?}"
            );
            assert_eq!(
                step_round(from, direction, forward),
                round,
                "{from} {direction:?}"
            );
        }
    }

    #[test]
    fn typing_skips_filled_squares_and_stops_at_the_edge() {
        let rack = rack("CATS", 0);
        let word = typed(&board(&[113]), &rack, 112, "CA");
        assert_eq!(cells(&word), vec![112, 114], "past the tile already there");
        assert_eq!(word.cursor, Some(115));

        let word = typed(&board(&[]), &rack, WIDTH - 1, "CA");
        assert_eq!(cells(&word), vec![WIDTH - 1], "nowhere left on the row");
        assert_eq!(
            word.cursor,
            Some(WIDTH - 1),
            "the cursor stays on the last tile"
        );
    }

    #[test]
    fn typing_takes_the_letter_then_a_blank_then_nothing() {
        let word = typed(&board(&[]), &rack("E", 1), 112, "EEE");
        assert_eq!(
            word.staged
                .iter()
                .map(|staged| staged.tile)
                .collect::<Vec<_>>(),
            vec![
                Tile::Letter(letter('E')),
                Tile::Blank {
                    acting_as: Some(letter('E'))
                }
            ]
        );
        let latin = Alphabet::latin26();
        assert_eq!(tile_text(word.staged[1].tile, &latin), "e");
        assert_eq!(tile_text(Tile::Blank { acting_as: None }, &latin), "?");
        let spanish = VariantRules::spanish().alphabet;
        let rr = Tile::Blank {
            acting_as: spanish.to_letter("RR"),
        };
        assert_eq!(tile_text(rr, &spanish), "rr");
    }

    #[test]
    fn arrows_go_round_the_edge_and_past_tiles() {
        let row_but_five: Vec<usize> = (0..WIDTH).filter(|x| *x != 5).collect();
        let whole_row: Vec<usize> = (0..WIDTH).collect();
        for (name, filled, from, onto_occupied, to) in [
            ("round the edge", &[][..], WIDTH - 1, false, 0),
            ("past tiles", &[1, 2][..], 0, false, 3),
            ("onto a tile with a modifier", &[1, 2][..], 0, true, 1),
            (
                "round to the one free square",
                &row_but_five[..],
                6,
                false,
                5,
            ),
            ("nowhere to go", &whole_row[..], 4, false, 4),
        ] {
            let mut composition = at(from);
            composition.move_cursor(&board(filled), Horizontal, true, onto_occupied);
            assert_eq!(composition.cursor, Some(to), "{name}");
        }
        let mut none = Composition::default();
        none.move_cursor(&board(&[]), Horizontal, true, false);
        assert_eq!(none.cursor, None);
    }

    #[test]
    fn backspace_takes_back_one_tile_and_delete_leaves_the_cursor() {
        let mut word = typed(&board(&[]), &rack("CAT", 0), 112, "CAT");
        word.backspace(&board(&[]));
        assert_eq!((cells(&word), word.cursor), (vec![112, 113], Some(114)));
        word.cursor = Some(112);
        word.delete();
        assert_eq!((cells(&word), word.cursor), (vec![113], Some(112)));
        // On a staged tile, it takes that one.
        word.cursor = Some(113);
        word.backspace(&board(&[]));
        assert_eq!((cells(&word), word.cursor), (vec![], Some(113)));

        // It steps over played tiles, and stops at the edge.
        let mut composition = at(12);
        composition.backspace(&board(&[10, 11]));
        assert_eq!(composition.cursor, Some(9));
        let mut composition = at(0);
        composition.backspace(&board(&[]));
        assert_eq!(composition.cursor, Some(0));
    }

    #[test]
    fn the_direction_comes_from_the_tiles_then_the_cursor_then_the_neighbours() {
        let beside = [111];
        let above = [112 - WIDTH];
        let both = [111, 112 - WIDTH];
        for (name, filled, staged, cursor, set, direction) in [
            ("nothing staged", &[][..], &[][..], None, None, Horizontal),
            ("one alone", &[], &[112], None, None, Horizontal),
            ("a tile beside it", &beside, &[112], None, None, Horizontal),
            ("a tile above it", &above, &[112], None, None, Vertical),
            (
                "tiles on both",
                &both,
                &[112],
                None,
                Some(Vertical),
                Vertical,
            ),
            (
                "two in a row",
                &[],
                &[100, 102],
                None,
                Some(Vertical),
                Horizontal,
            ),
            ("two in a column", &[], &[100, 130], None, None, Vertical),
            (
                "the cursor beside it",
                &[],
                &[112],
                Some(113),
                None,
                Horizontal,
            ),
            (
                "the cursor below it",
                &[],
                &[112],
                Some(127),
                None,
                Vertical,
            ),
            (
                "the cursor over what was set",
                &[],
                &[112],
                Some(113),
                Some(Vertical),
                Horizontal,
            ),
            ("the cursor on it", &[], &[112], Some(112), None, Horizontal),
            (
                "the cursor off its lines",
                &[],
                &[112],
                Some(128),
                Some(Vertical),
                Vertical,
            ),
            (
                "set, with no cursor",
                &[],
                &[112],
                None,
                Some(Vertical),
                Vertical,
            ),
        ] {
            let composition = Composition {
                cursor,
                direction: set,
                ..with_tiles(staged)
            };
            assert_eq!(composition.direction(&board(filled)), direction, "{name}");
        }
    }

    #[test]
    fn a_lone_tile_can_be_turned_and_two_cannot() {
        let empty = board(&[]);
        let mut one = typed(&empty, &rack("CAT", 0), 112, "C");
        one.turn(&empty);
        assert_eq!((one.direction(&empty), one.cursor), (Vertical, Some(127)));
        one.turn(&empty);
        assert_eq!((one.direction(&empty), one.cursor), (Horizontal, Some(113)));
        let mut two = with_tiles(&[112, 113]);
        two.turn(&empty);
        assert_eq!(two, with_tiles(&[112, 113]));
    }

    #[test]
    fn a_rack_tile_goes_down_at_the_cursor_and_comes_back_when_clicked_again() {
        let empty = board(&[]);
        let rack = rack("AB", 1);
        let mut composition = Composition::default();
        composition.click_rack_tile(&empty, &rack, 1);
        assert!(composition.staged.is_empty(), "no square chosen");
        composition.select(&empty, 112);
        composition.click_rack_tile(&empty, &rack, 1);
        assert_eq!(cells(&composition), vec![112]);
        let used = |c: &Composition| {
            rack_tiles(&rack, &c.staged)
                .iter()
                .map(|t| t.is_used)
                .collect::<Vec<_>>()
        };
        assert_eq!(used(&composition), vec![false, true, false]);
        composition.click_rack_tile(&empty, &rack, 1);
        assert_eq!(
            (cells(&composition), composition.cursor),
            (vec![], Some(112))
        );

        // Staged from AABC, and the rack is then ABCX: the tile that
        // shows as used is the one a click takes back.
        let mut staged = with_tiles(&[]);
        staged.select(&empty, 112);
        staged.click_rack_tile(&empty, &super::tests::rack("AABC", 0), 3);
        let after = super::tests::rack("ABCX", 0);
        let used = rack_tiles(&after, &staged.staged)
            .iter()
            .position(|tile| tile.is_used);
        assert_eq!(used, Some(2));
        staged.click_rack_tile(&empty, &after, 2);
        assert!(staged.staged.is_empty());

        // A blank put down by hand waits for its letter.
        composition.click_rack_tile(&empty, &rack, 2);
        assert_eq!(composition.staged[0].tile, Tile::Blank { acting_as: None });
        composition.name_blank(letter('Z'));
        let z = Tile::Blank {
            acting_as: Some(letter('Z')),
        };
        assert_eq!(composition.staged[0].tile, z);
        composition.move_staged(&empty, 112, 50);
        assert_eq!(
            (cells(&composition), composition.staged[0].tile),
            (vec![50], z)
        );
    }

    #[test]
    fn a_taken_square_or_a_used_tile_refuses() {
        let filled = board(&[113]);
        let rack = rack("AB", 0);
        let mut composition = Composition::default();
        composition.select(&filled, 113);
        assert_eq!(composition.cursor, None);
        composition.drop_rack_tile(&filled, &rack, 0, 113);
        assert!(composition.staged.is_empty(), "a played tile is there");
        composition.drop_rack_tile(&filled, &rack, 0, 112);
        composition.drop_rack_tile(&filled, &rack, 1, 112);
        assert_eq!(cells(&composition), vec![112], "a staged tile is there");
        composition.drop_rack_tile(&filled, &rack, 0, 115);
        assert_eq!(cells(&composition), vec![112], "the tile is already down");
        composition.move_staged(&filled, 112, 113);
        assert_eq!(cells(&composition), vec![112]);
    }

    #[test]
    fn staged_tiles_are_marked_in_a_rack_that_has_changed() {
        let staged = |id, c| StagedTile {
            cell: id,
            rack_tile_id: id,
            tile: Tile::Letter(letter(c)),
        };
        // B was second, and is now third.
        let tiles = rack_tiles(&rack("AABC", 0), &[staged(1, 'B')]);
        let used: Vec<_> = tiles.iter().filter(|t| t.is_used).map(|t| t.id).collect();
        assert_eq!(used, vec![2]);
        // Two of a letter are told apart.
        let tiles = rack_tiles(&rack("EE", 0), &[staged(1, 'E')]);
        assert_eq!(
            tiles.iter().map(|t| t.is_used).collect::<Vec<_>>(),
            vec![false, true]
        );
    }

    #[test]
    fn an_exchange_takes_the_staged_tiles_back_and_toggles_each_choice() {
        let rack = rack("AB", 1);
        let mut composition = with_tiles(&[112]);
        composition.toggle_exchange(&rack, 0);
        assert!(!composition.is_exchanging(), "nothing to choose for");
        composition.start_exchange();
        assert!(composition.staged.is_empty());
        composition.toggle_exchange(&rack, 0);
        composition.toggle_exchange(&rack, 2);
        composition.toggle_exchange(&rack, 0);
        composition.toggle_exchange(&rack, 9);
        assert_eq!(
            composition.exchange,
            Some(vec![(2, Tile::Blank { acting_as: None })])
        );

        // Chosen from AABC, C is the tile marked once the rack is BCXY, and
        // the one a click takes back.
        composition.start_exchange();
        composition.toggle_exchange(&super::tests::rack("AABC", 0), 3);
        let now = super::tests::rack("BCXY", 0);
        assert_eq!(composition.chosen(&now), BTreeSet::from([1]));
        composition.toggle_exchange(&now, 1);
        assert_eq!(composition.exchange, Some(vec![]));
    }

    #[test]
    fn the_move_starts_at_the_first_tile_and_counts_along_its_line() {
        let empty = board(&[]);
        for (name, staged, start, direction, offsets) in [
            (
                "across, staged backwards",
                &[114, 112][..],
                (7, 7),
                Horizontal,
                &[0, 2][..],
            ),
            ("down", &[112, 142], (7, 7), Vertical, &[0, 2]),
            ("one tile", &[0], (0, 0), Horizontal, &[0]),
        ] {
            let candidate = with_tiles(staged).candidate(&empty).expect(name);
            assert_eq!(candidate.start, Position::new(start.0, start.1), "{name}");
            assert_eq!(candidate.direction, direction, "{name}");
            let along: Vec<_> = candidate.tiles.iter().map(|t| t.offset).collect();
            assert_eq!(along, offsets, "{name}");
        }
        assert!(with_tiles(&[]).candidate(&empty).is_err());
        assert!(
            with_tiles(&[112, 128]).candidate(&empty).is_err(),
            "off one line"
        );
        assert!(
            with_tiles(&[112, 127, 113]).candidate(&empty).is_err(),
            "an L"
        );
    }

    #[test]
    fn a_preview_scores_a_word_and_says_when_it_is_not_one() {
        let rules = VariantRules::official();
        let dictionary = rules_shared::dictionary_by_name(&rules.language).unwrap();
        let empty = board(&[]);
        let rack = rack("CATXX", 0);
        let preview =
            |word: &str| typed(&empty, &rack, 112, word).preview(&empty, &rack, &rules, dictionary);
        assert_eq!(preview(""), None);
        let cat = preview("CAT").unwrap();
        assert!(
            cat.is_legal && cat.headline.starts_with("CAT for"),
            "{cat:?}"
        );
        assert!(cat.score.is_some());
        let xx = preview("XX").unwrap();
        assert_eq!((xx.is_legal, xx.score), (false, None));
    }

    #[test]
    fn a_rack_keeps_the_players_order() {
        let tiles = rack_tiles(&rack("ABCD", 0), &[]);
        let ids = |order: &Vec<usize>| {
            in_order(&tiles, Some(order))
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&vec![2, 0, 1, 3]), vec![2, 0, 1, 3]);
        assert_eq!(
            ids(&vec![2, 0, 1]),
            vec![0, 1, 2, 3],
            "an order of another rack"
        );
        assert_eq!(in_order(&tiles, None), tiles);
        for (dragged, target, after) in [
            (0, 2, [1, 0, 2, 3]),
            (3, 1, [0, 3, 1, 2]),
            (1, 1, [0, 1, 2, 3]),
            (9, 1, [0, 1, 2, 3]),
            (0, 9, [0, 1, 2, 3]),
        ] {
            let mut order = vec![0, 1, 2, 3];
            move_in_order(&mut order, dragged, target);
            assert_eq!(order, after, "{dragged} onto {target}");
        }
        let mut order: Vec<usize> = (0..7).collect();
        shuffle(&mut order);
        order.sort_unstable();
        assert_eq!(order, (0..7).collect::<Vec<_>>());
    }
}
