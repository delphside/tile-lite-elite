use dioxus::prelude::*;
use game_wire::{GameStatus, PlayerId};

use crate::client::{Client, SetUp};
use crate::components::open_game::{Chat, SeatTable};
use crate::components::set_up::{AddSeats, GameTerms, StartRow, Terms};
use crate::new_game::{NewGame, Stage};
use crate::new_games::NewGameId;
use crate::seats::{seats_of, start_waits_for};
use crate::terms::Term;

/// One panel for a new game from its button to its start (71-07, *Setting up a
/// game*). Creating the game changes where its rows come from and nothing about
/// where they are.
#[component]
pub fn NewGamePanel(client: Client, id: NewGameId, game: NewGame) -> Element {
    // The game's own state, once it exists.
    let screen = match &game.stage {
        Stage::Local | Stage::Sending(_) => None,
        Stage::Created(_) => client.screen(),
    };
    let view = screen.as_ref().map(|screen| screen.view.clone());
    let seats = match (&view, &*client.session.read()) {
        (Some(view), _) => seats_of(view),
        (None, Some(session)) => {
            game.seat_rows(&PlayerId(session.player_id.clone()), &session.display_name)
        }
        (None, None) => Vec::new(),
    };
    let is_ready = view.is_some() || game.hours().is_some();
    let waits_for = match &view {
        Some(view) => client.terms().start_waits_for(view),
        None => (!is_ready).then(|| "A game needs a time per move".to_string()),
    };
    let waits_for = start_waits_for(&seats).or(waits_for);
    let is_fixed = matches!(game.stage, Stage::Sending(_));
    let of = match &game.stage {
        Stage::Created(game) => SetUp::Game(game.clone()),
        Stage::Local | Stage::Sending(_) => SetUp::NewGame(id),
    };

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
                is_fixed,
                on_change: move |message| client.change_seats(id, message),
            }
            AddSeats {
                client,
                of: of.clone(),
                is_ready: is_ready && !is_fixed,
                on_add: move |row| client.add_to_new_game(id, row),
            }
            if let Some(view) = &view {
                GameTerms { client, view: view.clone(), is_creator: true }
            } else {
                Terms {
                    edition: game.edition.clone(),
                    hours: game.hours.clone(),
                    is_disabled: is_fixed,
                    on_choose: move |(term, chosen): (Term, String)| {
                        client
                            .change_new_game(id, |game| match term {
                                Term::Edition => game.edition = chosen,
                                Term::TimeLimit => game.hours = chosen,
                            });
                    },
                }
            }
            StartRow {
                client,
                of,
                waits_for,
                is_fixed,
                on_start: move |_| client.start_new_game(id),
                on_remove: move |_| client.remove_new_game(id),
            }
            if let Some(view) = view {
                Chat { client, view }
            }
        }
    }
}
