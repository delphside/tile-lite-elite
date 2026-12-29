use std::collections::HashMap;

use api::game::GameRelationship;
use dioxus::prelude::*;
use game_wire::{GameStatus, PlayerId};

use crate::client::Client;
use crate::components::new_game_panel::NewGamePanel;
use crate::components::open_game::OpenGame;
use crate::edition_label::edition_label;
use crate::new_game::{DEFAULT_ENGINE_ID, LocalSeat, NewGame, Stage};
use crate::new_games::NewGameId;
use crate::seats::{
    GameList, GameRow, OpenSeatRow, SeatRow, aborted_label, only_invitation, seats_of,
    start_waits_for,
};
use crate::time_format::format_relative_time;

/// The buttons that open a new game's panel. Which one was pressed sets only
/// what the panel starts with (71-07, *Setting up a game*).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewGameButton {
    NewGame,
    BotShowdown,
}

impl NewGameButton {
    const ALL: [Self; 2] = [Self::NewGame, Self::BotShowdown];

    fn label(self) -> &'static str {
        match self {
            Self::NewGame => "New Game",
            Self::BotShowdown => "Bot Showdown!",
        }
    }

    /// The seats it starts with, any bot being this one.
    fn starts_with(self, engine: &str) -> Vec<LocalSeat> {
        let bot = || LocalSeat::Bot(engine.to_string());
        match self {
            Self::NewGame => vec![LocalSeat::Own],
            Self::BotShowdown => vec![bot(), bot()],
        }
    }
}

/// The player's games, the seats anybody may take, and the panel for a new
/// game.
#[component]
pub fn GamesPanel(
    client: Client,
    /// game_id -> the `created_at` of the last chat message this device has
    /// seen for that game — see `crate::local_storage::StoredChatWatermarks`.
    /// Used only to decide whether to show the unread-mail icon in the list.
    chat_watermarks: HashMap<String, i64>,
) -> Element {
    let is_loading = client.is_loading();
    let can_create = client.viewer().is_some();
    let new_game = client.new_game();
    // The game in the panel is not in the list as well.
    let new_games = client.new_games_listed();
    let set_up = new_game.as_ref().and_then(|(_, game)| match &game.stage {
        Stage::Created(game) => Some(game.clone()),
        Stage::Local | Stage::Sending(_) => None,
    });

    let GameList { games, open_seats } = (client.games)();
    let nothing_listed = games.is_empty() && open_seats.is_empty() && new_games.is_empty();
    let section = |title: &'static str,
                   new_games: Vec<(NewGameId, NewGame)>,
                   belongs: fn(GameRelationship) -> bool| {
        let rows: Vec<GameRow> = games
            .iter()
            .filter(|game| belongs(game.relationship) && Some(&game.id) != set_up.as_ref())
            .cloned()
            .collect();
        rsx! {
            if !rows.is_empty() || !new_games.is_empty() {
                div { class: "games-list-section",
                    h3 { class: "games-list-section-title", "{title}" }
                    div { class: "games-list",
                        for (id , game) in new_games {
                            NewGameEntry { key: "new-{id}", client, id, game }
                        }
                        for game in rows {
                            GameEntry {
                                key: "{game.id.0}",
                                client,
                                has_unread: has_unread_chat(&game, &chat_watermarks),
                                game,
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        aside { class: "games-panel",
            div { class: "games-panel-header",
                h2 { "Games" }
                button {
                    class: "toggle-button toggle-button-muted",
                    disabled: is_loading,
                    onclick: move |_| client.refresh(),
                    "Refresh"
                }
            }
            if can_create {
                div { class: "games-panel-new-game",
                    for button in NewGameButton::ALL {
                        button {
                            key: "{button.label()}",
                            class: "toggle-button",
                            disabled: is_loading,
                            onclick: move |_| {
                                let bots = client.bots.peek().clone();
                                let first = bots.first().map_or(DEFAULT_ENGINE_ID, |(engine, _)| engine);
                                client.set_up(NewGame::new(&button.starts_with(first)));
                            },
                            "{button.label()}"
                        }
                    }
                }

                if let Some((id, game)) = new_game {
                    NewGamePanel { key: "{id}", client, id, game }
                }
            } else {
                p { class: "empty-copy", "Sign in to create or join games." }
            }

            if nothing_listed {
                p { class: "empty-copy", "No games yet." }
            }
            {section("Your turn", Vec::new(), |r| r == GameRelationship::YourTurn)}
            // A game you created and hold no seat in is yours to watch and
            // manage, so it is listed with the ones you play.
            {section("Your games", new_games, |r| {
                matches!(r, GameRelationship::Participant | GameRelationship::Creator)
            })}
            {section("Invited by name", Vec::new(), |r| r == GameRelationship::Invited)}
            if !open_seats.is_empty() {
                div { class: "games-list-section",
                    h3 { class: "games-list-section-title", "Open invitations" }
                    div { class: "games-list",
                        for open in open_seats {
                            OpenSeat { key: "{open.game.0}-{open.seat.0}", client, open }
                        }
                    }
                }
            }
        }
    }
}

/// One game in the list, with its seats, chat and management below it while it
/// is the one open.
#[component]
fn GameEntry(client: Client, game: GameRow, has_unread: bool) -> Element {
    let is_selected = client.selected().as_ref() == Some(&game.id);
    let viewer = client.viewer();
    let is_loading = client.is_loading();
    // The open game answers from its live state. Its entry in the list is up to
    // a poll behind, and would visibly disagree with the board beside it.
    let screen = client.screen().filter(|_| is_selected);
    let (status, seats) = screen.as_ref().map_or_else(
        || (game.status, game.seats.clone()),
        |screen| (screen.status(), seats_of(&screen.view)),
    );
    // This game's own answer, not HAS_UNREAD_CHAT, which speaks for every game.
    let has_unread = if screen.is_some() {
        crate::app::UNREAD_IS_THIS_GAME()
    } else {
        has_unread
    };
    let (slug, label) = status_words(status, &seats);
    // A spent seat is nobody's, so it is not one of the sides.
    let sides: Vec<&str> = seats
        .iter()
        .filter(|seat| !seat.is_spent())
        .map(|seat| seat.name.as_str())
        .collect();
    let sides = name_sides(&sides);
    let to_select = game.id.clone();
    // The open game's invitations are answered on its own seats, so there is
    // one Accept for each seat on the page.
    let invitation = only_invitation(&seats, viewer.as_ref())
        .filter(|_| !is_selected && status == GameStatus::Waiting);

    rsx! {
        div { class: "game-row-wrapper",
            button {
                class: if is_selected { "game-row game-row-active" } else { "game-row" },
                onclick: move |_| client.select(to_select.clone()),
                div { class: "game-row-top",
                    span { class: "game-status-badge game-status-{slug}",
                        "{label}"
                    }
                    if has_unread {
                        // Same two colours as the rack indicator: gold when
                        // this is the game you are in, clay when it is one you
                        // are not. Reading the rack icon then tells you which
                        // row to look for.
                        button {
                            class: if is_selected {
                                "game-row-unread-mail game-row-unread-mail-here"
                            } else {
                                "game-row-unread-mail game-row-unread-mail-elsewhere"
                            },
                            title: "New message — click to read it",
                            // The row's own click selects the game; this adds
                            // the second half of the promise, scrolling to the
                            // messages once the panel exists. Left to bubble so
                            // the selection still happens exactly once.
                            onclick: move |_| {
                                *crate::app::SCROLL_CHAT_PENDING.write() = true;
                            },
                            "✉"
                        }
                    }
                    span { class: "game-row-time", "{format_relative_time(game.last_activity_at)}" }
                }
                p { class: "game-row-participants", "{sides}" }
                p { class: "game-row-variant", "{edition_label(&game.variant)}" }
            }
            if is_selected {
                OpenGame { client, game: game.clone(), screen }
            }
            if let Some(seat) = invitation {
                div { class: "game-row-invite-actions",
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: {
                            let game = game.id.clone();
                            move |_| client.accept(game.clone(), seat)
                        },
                        "Accept"
                    }
                    button {
                        class: "toggle-button toggle-button-muted",
                        disabled: is_loading,
                        onclick: {
                            let game = game.id.clone();
                            move |_| client.decline(game.clone(), seat)
                        },
                        "Decline"
                    }
                }
            }
        }
    }
}

/// A new game that is not in the panel, which choosing it puts there.
#[component]
fn NewGameEntry(client: Client, id: NewGameId, game: NewGame) -> Element {
    let seats = client.session.read().as_ref().map_or_else(Vec::new, |own| {
        game.seat_rows(&PlayerId(own.player_id.clone()), &own.display_name)
    });
    let sides: Vec<&str> = seats.iter().map(|seat| seat.name.as_str()).collect();
    rsx! {
        div { class: "game-row-wrapper",
            button {
                class: "game-row",
                onclick: move |_| client.choose_new_game(id),
                div { class: "game-row-top",
                    span { class: "game-status-badge game-status-new",
                        if game.may_be_saved { "May have been saved" } else { "Not saved" }
                    }
                }
                p { class: "game-row-participants", "{name_sides(&sides)}" }
                p { class: "game-row-variant", "{edition_label(&game.edition)}" }
            }
        }
    }
}

fn name_sides(sides: &[&str]) -> String {
    if sides.is_empty() {
        "No seats yet".to_string()
    } else {
        sides.join(" vs ")
    }
}

/// A seat anybody may take, in a game the player is not in (GAME-10).
#[component]
fn OpenSeat(client: Client, open: OpenSeatRow) -> Element {
    let is_loading = client.is_loading();
    rsx! {
        div { class: "open-seat",
            div { class: "game-row-top",
                span { class: "game-row-participants", "{open.creator}" }
                span { class: "game-row-time", "{format_relative_time(open.created_at)}" }
            }
            p { class: "game-row-variant",
                "{edition_label(&open.variant)} · {open.seats_filled} of {open.seats_total} seats filled"
            }
            div { class: "game-row-invite-actions",
                button {
                    class: "toggle-button",
                    disabled: is_loading,
                    onclick: move |_| client.accept(open.game.clone(), open.seat),
                    "Accept"
                }
            }
        }
    }
}

/// True if this game has a chat message this device hasn't marked as seen
/// yet (see `crate::local_storage::StoredChatWatermarks`). A game with no
/// messages at all, or whose latest message matches our stored watermark,
/// is never unread.
/// Should a row show the unread-mail icon, for a game that is **not** open?
///
/// The open game does not use this: it has live messages, and asking the same
/// question of a summary that is up to ten seconds old would let its row
/// disagree with the rack indicator beside it. Both take the open game's answer
/// from one place — see `HAS_UNREAD_CHAT`.
///
/// `last_message_received_at` already excludes the viewer's own messages — the
/// server answers that, since the games list carries no messages for a client
/// to check for itself.
///
/// Strictly newer than the watermark, not merely different from it: the
/// watermark is the newest message *seen* of any sender, so sending a message
/// and reading it pushes the mark past the last one received. An inequality
/// would call that unread.
fn has_unread_chat(game: &GameRow, chat_watermarks: &HashMap<String, i64>) -> bool {
    game.last_message_received_at.is_some_and(|received| {
        chat_watermarks
            .get(&game.id.0)
            .is_none_or(|seen| received > *seen)
    })
}

/// The end of the class name for a game's status, and its words.
fn status_words(status: GameStatus, seats: &[SeatRow]) -> (&'static str, &'static str) {
    match status {
        GameStatus::Waiting if start_waits_for(seats).is_none() => ("ready", "Ready to start"),
        GameStatus::Waiting => ("waiting", "Waiting"),
        GameStatus::Active => ("active", "Playing"),
        GameStatus::Finished => ("finished", "Finished"),
        GameStatus::Aborted => ("aborted", aborted_label(seats)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// U12: the two buttons of 71-07's *Setting up a game*.
    #[test]
    fn each_new_game_button_sets_its_seats() {
        let bot = || LocalSeat::Bot("steady-v2".to_string());
        let starts: Vec<_> = NewGameButton::ALL
            .into_iter()
            .map(|button| (button.label(), button.starts_with("steady-v2")))
            .collect();
        assert_eq!(
            starts,
            [
                ("New Game", vec![LocalSeat::Own]),
                ("Bot Showdown!", vec![bot(), bot()]),
            ]
        );
    }

    fn summary_with_last_message_at(last_message_at: Option<i64>) -> GameRow {
        GameRow {
            id: game_wire::GameId("game-1".to_string()),
            status: GameStatus::Active,
            variant: "official".to_string(),
            seats: Vec::new(),
            last_activity_at: 0,
            relationship: GameRelationship::Participant,
            last_message_received_at: last_message_at,
        }
    }

    #[test]
    fn no_unread_chat_when_the_game_has_never_had_a_message() {
        let summary = summary_with_last_message_at(None);
        assert!(!has_unread_chat(&summary, &HashMap::new()));
    }

    #[test]
    fn unread_chat_when_theres_no_watermark_for_the_game_yet() {
        let summary = summary_with_last_message_at(Some(100));
        assert!(has_unread_chat(&summary, &HashMap::new()));
    }

    #[test]
    fn no_unread_chat_when_the_watermark_matches_the_latest_message() {
        let summary = summary_with_last_message_at(Some(100));
        let mut watermarks = HashMap::new();
        watermarks.insert("game-1".to_string(), 100);
        assert!(!has_unread_chat(&summary, &watermarks));
    }

    /// Your own message must not light your own row.
    ///
    /// The server excludes it, so `last_message_received_at` is simply empty
    /// when the only messages are yours — the case that previously lit the row
    /// for something you had just typed.
    #[test]
    fn no_unread_chat_when_every_message_is_your_own() {
        let summary = summary_with_last_message_at(None);
        assert!(!has_unread_chat(&summary, &HashMap::new()));
    }

    /// Reading your own newest message pushes the watermark past the last one
    /// received, which an inequality would report as unread.
    #[test]
    fn no_unread_chat_when_the_watermark_has_overtaken_the_last_received() {
        let summary = summary_with_last_message_at(Some(100));
        let mut watermarks = HashMap::new();
        watermarks.insert("game-1".to_string(), 150);
        assert!(!has_unread_chat(&summary, &watermarks));
    }

    #[test]
    fn unread_chat_when_the_watermark_is_stale() {
        let summary = summary_with_last_message_at(Some(200));
        let mut watermarks = HashMap::new();
        watermarks.insert("game-1".to_string(), 100);
        assert!(has_unread_chat(&summary, &watermarks));
    }
}
