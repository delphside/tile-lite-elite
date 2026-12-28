use dioxus::prelude::*;
use game_wire::{GameStatus, PlayerId};

use crate::client::{Client, SeatLine};
use crate::components::open_game::{AbortGame, AddSeat, Chat, SeatTable, StartRow};
use crate::edition_label::edition_label;
use crate::new_game::{NewGame, Stage, hours_allowed, hours_from_seconds};
use crate::new_games::NewGameId;
use crate::seats::{seats_of, start_waits_for};

/// One panel for a new game from its button to its start (71-07, *Setting up a
/// game*). Creating the game changes where its rows come from and nothing about
/// where they are.
#[component]
pub fn NewGamePanel(client: Client, id: NewGameId, game: NewGame) -> Element {
    // The game's own state, once it exists.
    let screen = match &game.stage {
        Stage::Local | Stage::Sending { .. } => None,
        Stage::Created(_) => client.screen(),
    };
    let view = screen.as_ref().map(|screen| screen.view.clone());
    let seats = match (&view, &*client.session.read()) {
        (Some(view), _) => seats_of(view),
        (None, Some(session)) => {
            game.rows(&PlayerId(session.player_id.clone()), &session.display_name)
        }
        (None, None) => Vec::new(),
    };
    let is_ready = game.hours().is_some();
    let waits_for = start_waits_for(&seats)
        .or_else(|| (!is_ready).then(|| "A game needs a time per move".to_string()));
    let is_fixed = game.stage != Stage::Local;

    rsx! {
        div { class: "games-panel-detail game-builder",
            div { class: "game-row-top",
                span { class: "game-status-badge game-status-new", "New" }
            }
            SeatTable {
                client,
                game: view.as_ref().map(|view| view.game_id.clone()),
                status: GameStatus::Waiting,
                seats,
                variant: game.edition.clone(),
                screen,
                is_creator: true,
                on_change: move |message| client.change_seats(id, message),
            }
            AddSeat {
                client,
                line: match &game.stage {
                    Stage::Created(game) => SeatLine::Game(game.clone()),
                    Stage::Local | Stage::Sending { .. } => SeatLine::NewGame(id),
                },
                is_ready,
                on_add: move |seat| client.add_to_new_game(id, seat),
            }
            if let Some(view) = &view {
                p { class: "game-builder-terms",
                    "Edition: {edition_label(view.variant.name())}"
                }
                p { class: "game-builder-terms",
                    "Time per move: {hours_from_seconds(view.move_time_limit_seconds)} hours"
                }
            } else {
                Terms { client, id, game: game.clone(), is_fixed }
            }
            StartRow {
                client,
                waits_for,
                on_start: move |_| client.start_new_game(id),
            }
            if let Some(view) = view {
                AbortGame { client }
                Chat { client, view }
            } else {
                div { class: "game-builder-add-row",
                    button {
                        class: "toggle-button toggle-button-muted",
                        disabled: is_fixed,
                        onclick: move |_| client.cancel_new_game(id),
                        "Cancel"
                    }
                }
            }
        }
    }
}

/// What the game is played by, which can be changed until somebody is invited
/// to play by it.
#[component]
fn Terms(client: Client, id: NewGameId, game: NewGame, is_fixed: bool) -> Element {
    let (least, most) = hours_allowed();
    rsx! {
        div { class: "game-builder-variant",
            label { r#for: "new-game-edition", "Edition: " }
            select {
                id: "new-game-edition",
                disabled: is_fixed,
                value: "{game.edition}",
                onchange: move |event| {
                    client.change_new_game(id, |game| game.edition = event.value());
                },
                // A list drawn afresh is given its value before it has options, so
                // the one chosen says so itself.
                for name in rules_shared::VariantRules::EDITION_NAMES {
                    option {
                        value: "{name}",
                        selected: game.edition == *name,
                        "{edition_label(name)}"
                    }
                }
            }
        }
        div { class: "game-builder-time-limit",
            label { r#for: "new-game-hours", "Time per move (hours): " }
            input {
                id: "new-game-hours",
                r#type: "number",
                disabled: is_fixed,
                min: "{least}",
                max: "{most}",
                class: "seat-draft-name-input",
                value: "{game.hours}",
                oninput: move |event| {
                    client.change_new_game(id, |game| game.hours = event.value());
                },
            }
            if game.hours().is_none() {
                div { class: "seat-draft-hint",
                    "Between {least} and {most} hours ({most / 24} days)."
                }
            }
        }
        p { class: "games-panel-hint", "Your first invitation fixes the edition and the time." }
    }
}
