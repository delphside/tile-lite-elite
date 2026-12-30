use dioxus::prelude::*;
use rules_shared::{BoardCell, BoardState, Premium, Tile, VariantRules};

use crate::client::{Client, Drag};
use crate::compose::{cell_of, tile_text, tile_value};
use crate::state::Screen;

/// The board as drawn, with the tiles the player has staged on it. With no
/// game open it is an empty board of the default edition, which every edition's
/// layout is.
#[component]
pub fn BoardView(client: Client, screen: Option<Screen>, on_click: EventHandler<()>) -> Element {
    let rules = screen
        .as_ref()
        .map_or_else(VariantRules::official, |screen| screen.view.variant.rules());
    let board = screen
        .as_ref()
        .map_or_else(|| BoardState::new(&rules), |screen| screen.drawn.board);
    let can_stage = screen.as_ref().is_some_and(Screen::can_stage);
    let can_take_back = screen.as_ref().is_some_and(Screen::can_compose);
    let just_played: Vec<usize> = screen.as_ref().map_or_else(Vec::new, |screen| {
        let played = screen.drawn.just_played(&screen.view);
        played.iter().copied().map(cell_of).collect()
    });
    let composition = screen.map(|screen| screen.composition).unwrap_or_default();

    let cells = board.cells.iter().enumerate().map(|(index, cell)| {
        let staged = composition.staged.iter().find(|tile| tile.cell == index);
        let is_staged = staged.is_some();
        let is_filled = matches!(cell, BoardCell::Filled(_));
        let is_selectable = can_stage && !is_filled;
        // A staged tile can be moved to another square, or dragged off the
        // board to go back to the rack.
        let is_draggable = is_staged && can_take_back;

        let premium = match cell {
            BoardCell::Empty(empty) => empty.premium,
            BoardCell::Filled(_) => Premium::Blank,
        };
        let mut class_name = format!("board-cell {}", premium_class(premium));
        for (applies, name) in [
            (is_filled, " board-cell-filled"),
            (is_staged, " board-cell-staged"),
            (is_selectable && !is_staged, " board-cell-droptarget"),
            (is_selectable, " board-cell-clickable"),
            (composition.cursor == Some(index), " board-cell-selected"),
            (
                is_filled && just_played.contains(&index),
                " board-cell-last-move",
            ),
        ] {
            if applies {
                class_name.push_str(name);
            }
        }
        let played = match cell {
            // A played blank shows its letter as any other tile does, and is
            // told apart by scoring nothing.
            BoardCell::Filled(filled) => Some((
                tile_text(Tile::Letter(filled.letter), &rules.alphabet),
                if filled.is_blank {
                    0
                } else {
                    tile_value(Tile::Letter(filled.letter), &rules)
                },
            )),
            BoardCell::Empty(_) => None,
        };
        let staged = staged.map(|staged| {
            (
                tile_text(staged.tile, &rules.alphabet),
                tile_value(staged.tile, &rules),
            )
        });

        rsx! {
            div {
                key: "{index}",
                class: "{class_name}",
                draggable: "{is_draggable}",
                // Every square takes the drop, not only a free one. The browser
                // sends no `drop` to a square that does not ask for it, and
                // then a tile dropped on a taken square, which stays where it
                // was, could not be told from one dropped off the board, which
                // goes back to the rack.
                ondragover: move |event| event.prevent_default(),
                ondrop: move |event| {
                    event.prevent_default();
                    let mut drag = client.drag;
                    let Some(dragged) = drag.write().take() else { return };
                    if can_stage {
                        client.compose(|move_, board, rack| match dragged {
                            Drag::Rack(id) => move_.drop_rack_tile(board, rack, id, index),
                            Drag::Staged(from) => move_.move_staged(board, from, index),
                        });
                    }
                },
                ondragstart: move |_| {
                    if is_draggable {
                        let mut drag = client.drag;
                        drag.set(Some(Drag::Staged(index)));
                    }
                },
                // Comes after any drop. Still being dragged from here means
                // that no square took it.
                ondragend: move |_| {
                    let mut drag = client.drag;
                    if drag.write().take() == Some(Drag::Staged(index)) {
                        client.compose(|move_, _, _| move_.take_back(index));
                    }
                },
                onclick: move |_| {
                    // A tap is the only way to take back a single tile on a
                    // touch screen, which has no right-click.
                    if is_staged && can_take_back {
                        client.compose(|move_, _, _| move_.take_back(index));
                    } else if is_selectable {
                        on_click.call(());
                        client.compose(|move_, board, _| move_.select(board, index));
                    }
                },
                oncontextmenu: move |event| {
                    if is_staged && can_take_back {
                        event.prevent_default();
                        client.compose(|move_, _, _| move_.take_back(index));
                    }
                },
                if let Some((letter, value)) = played {
                    div { class: "tile-face",
                        span { class: "tile-letter", "{letter}" }
                        span { class: "tile-value", "{value}" }
                    }
                } else if let Some((letter, value)) = staged {
                    div { class: "tile-face tile-face-staged",
                        span { class: "tile-letter", "{letter}" }
                        span { class: "tile-value", "{value}" }
                    }
                } else {
                    div { class: "premium-label", "{premium_label(premium)}" }
                }
            }
        }
    });

    rsx! {
        div { class: "board-grid", {cells} }
    }
}

fn premium_class(premium: Premium) -> &'static str {
    match premium {
        Premium::Blank => "premium-blank",
        Premium::DoubleLetter => "premium-double-letter",
        Premium::TripleLetter => "premium-triple-letter",
        Premium::DoubleWord => "premium-double-word",
        Premium::TripleWord => "premium-triple-word",
    }
}

fn premium_label(premium: Premium) -> &'static str {
    match premium {
        Premium::Blank => "",
        Premium::DoubleLetter => "DL",
        Premium::TripleLetter => "TL",
        Premium::DoubleWord => "DW",
        Premium::TripleWord => "TW",
    }
}
