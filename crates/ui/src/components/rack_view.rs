use dioxus::prelude::*;
use rules_shared::Rack;

use crate::client::{Client, Drag};
use crate::compose::{RackTile, rack_tiles, tile_text, tile_value};
use crate::state::{CompositionKey, Screen};

/// The rack the player composes from, in the order they have put it in.
#[component]
pub fn RackView(client: Client, screen: Screen) -> Element {
    let (Some(key), Some(rack)) = (screen.key.clone(), screen.rack()) else {
        return rsx! {};
    };
    let rules = screen.view.variant.rules();
    let composition = &screen.composition;
    let can_stage = screen.can_stage();
    let can_take_back = screen.can_compose();
    let is_exchanging = composition.is_exchanging();
    let tiles = client.rack_in_order(&key, &rack_tiles(rack, &composition.staged));

    let faces = tiles.into_iter().map(|RackTile { id, tile, is_used }| {
        let is_chosen = composition
            .exchange
            .as_ref()
            .is_some_and(|chosen| chosen.contains_key(&id));
        let mut class_name = "rack-tile".to_string();
        if is_used {
            class_name.push_str(" rack-tile-used");
        }
        if is_chosen {
            class_name.push_str(" rack-tile-selected");
        }
        // Not only when the player may stage: a rack may be put in order on
        // anybody's turn.
        let is_draggable = !is_exchanging && !is_used;

        rsx! {
            div {
                key: "{id}",
                class: "{class_name}",
                draggable: "{is_draggable}",
                ondragstart: move |_| {
                    if is_draggable {
                        let mut drag = client.drag;
                        drag.set(Some(Drag::Rack(id)));
                    }
                },
                ondragend: move |_| {
                    let mut drag = client.drag;
                    drag.set(None);
                },
                // Asks for the drop, as a board square does.
                ondragover: move |event| event.prevent_default(),
                ondrop: move |event| {
                    event.prevent_default();
                    // A staged tile dropped here is left to the square it came
                    // from, which takes it back when the drag ends.
                    let mut drag = client.drag;
                    let dragged = *drag.peek();
                    if let Some(Drag::Rack(dragged)) = dragged {
                        client.move_rack_tile(dragged, id);
                        drag.set(None);
                    }
                },
                onclick: move |_| {
                    if is_exchanging {
                        client.compose(|move_, _, rack| move_.toggle_exchange(rack, id));
                    } else if can_stage || (is_used && can_take_back) {
                        client.compose(|move_, board, rack| move_.click_rack_tile(board, rack, id));
                    }
                },
                // The point value is placed within this inner box, which has
                // the padding, as it is on the board: see
                // `.rack-tile .tile-face` in main.css.
                div { class: "tile-face",
                    span { class: "tile-letter", "{tile_text(tile, &rules.alphabet)}" }
                    span { class: "tile-value", "{tile_value(tile, &rules)}" }
                }
            }
        }
    });

    rsx! {
        div { class: "rack-strip", {faces} }
    }
}

/// The rack of another seat the player holds. A click makes it the one they
/// compose from.
#[component]
pub fn OtherRack(client: Client, screen: Screen, seat: u8, name: String) -> Element {
    let Some(rack): Option<Rack> = crate::state::visible_rack(&screen.view, seat).copied() else {
        return rsx! {};
    };
    let key = CompositionKey {
        game: screen.view.game_id.clone(),
        seat,
    };
    let rules = screen.view.variant.rules();
    let faces = client
        .rack_in_order(&key, &rack_tiles(&rack, &[]))
        .into_iter()
        .map(|tile| {
            rsx! {
                span { key: "{tile.id}", class: "other-rack-tile", "{tile_text(tile.tile, &rules.alphabet)}" }
            }
        });
    rsx! {
        button {
            class: "other-rack",
            r#type: "button",
            title: "Play for {name}",
            onkeydown: move |event| leave_to_button(&event),
            onclick: move |_| client.choose_seat(seat),
            span { class: "other-rack-name", "{name}" }
            span { class: "other-rack-tiles", {faces} }
        }
    }
}

/// Enter and space press the button that has the focus, so they go no further:
/// the workspace's own keys would play or turn the word instead.
pub fn leave_to_button(event: &KeyboardEvent) {
    if event.key() == Key::Enter || event.key() == Key::Character(" ".to_string()) {
        event.stop_propagation();
    }
}
