use dioxus::prelude::*;
use game_wire::{
    ChatContent, GameId, GameMessage, GameStatus, GameView, MoveKind, MoveRecord, SeatId,
};

use crate::app::IS_ONLINE;
use crate::client::{Client, SetUp};
use crate::components::set_up::{AbortGame, AddSeats, GameTerms, Question, StartRow};
use crate::seats::{
    GameButton, GameRow, SeatOffers, SeatRow, Standing, game_buttons, is_member, said_by_the_game,
    seat_offers, seats_of, short_names, start_waits_for,
};
use crate::state::Screen;
use crate::time_format::format_relative_time;

/// The open game's entry in the list, opened out: who is in it, what its
/// creator can do with it, and its chat.
#[component]
pub fn OpenGame(
    client: Client,
    /// What the list knows of it, shown until its own state is here.
    game: GameRow,
    screen: Option<Screen>,
) -> Element {
    let of = SetUp::Game(game.id.clone());
    let viewer = client.viewer();
    let is_loading = client.is_loading();
    let status = screen.as_ref().map_or(game.status, Screen::status);
    let view = screen.as_ref().map(|screen| screen.view.clone());
    // Only the game's own state says who made it, so nothing is offered to its
    // creator until that is here.
    let is_creator = viewer.is_some() && view.as_ref().map(|view| &view.creator) == viewer.as_ref();
    let seats = view.as_ref().map_or_else(|| game.seats.clone(), seats_of);
    let chat = view.clone().filter(|view| is_member(view, viewer.as_ref()));
    // A game played out here is not over until its last move has been drawn.
    let is_drawn = view.as_ref().map(|view| view.status) == Some(status);
    let buttons = match (&view, &viewer) {
        (Some(view), Some(viewer)) if is_drawn => game_buttons(view, viewer),
        _ => Vec::new(),
    };
    let to_set_up = view
        .clone()
        .filter(|_| is_creator && status == GameStatus::Waiting);
    let to_read = view.clone().filter(|_| status == GameStatus::Waiting);
    let waits_for = view
        .as_ref()
        .and_then(|view| start_waits_for(&seats).or_else(|| client.terms().start_waits_for(view)));
    // Everybody in the game knows who may read its chat, a creator with no seat
    // included (GAME-12).
    let creator = view.as_ref().and_then(|view| {
        let creator = view.player(&view.creator)?;
        Some(creator.display_name.clone())
    });

    rsx! {
        div { class: "games-panel-detail",
            SeatTable {
                client,
                game: Some(game.id.clone()),
                status,
                seats,
                variant: game.variant.clone(),
                screen: screen.clone(),
                is_creator,
                on_change: move |message| client.send(message),
            }
            if let Some(creator) = creator {
                p { class: "games-panel-hint game-creator", "Created by {creator}" }
            }
            if to_set_up.is_some() {
                AddSeats {
                    client,
                    of: of.clone(),
                    is_ready: true,
                    on_add: move |row| client.add_seat(row),
                }
            }
            if let Some(view) = to_read {
                GameTerms { client, view, is_creator }
            }
            if buttons.contains(&GameButton::Start) {
                StartRow {
                    client,
                    of,
                    waits_for,
                    is_fixed: false,
                    on_start: move |_| client.start(),
                    on_remove: move |_| client.call_off(),
                }
            }
            if buttons.contains(&GameButton::Abort) {
                AbortGame { client }
            }
            if let Some(view) = view.filter(|_| buttons.contains(&GameButton::Hide)) {
                div { class: "game-builder-add-row",
                    button {
                        class: "toggle-button toggle-button-muted",
                        disabled: is_loading,
                        onclick: move |_| client.hide(view.clone()),
                        "Remove Game"
                    }
                }
            }
            if let Some(view) = chat {
                Chat { client, view }
            }
        }
    }
}

/// The game's messages, and the field for another.
#[component]
pub fn Chat(client: Client, view: GameView) -> Element {
    let viewer = client.viewer();
    let messages: Vec<_> = view
        .messages
        .iter()
        .filter(|message| message.content != ChatContent::Unknown)
        .collect();
    let game = view.game_id.clone();
    let draft = client.chat_draft(&game);
    rsx! {
        // No unread banner above the messages. It appeared and disappeared in
        // the flow of the panel, so the message list and everything under it
        // jumped by its height at the moment somebody was reading — and the
        // same signal is already in two calmer places: the game row's mail
        // icon, and the one beside the rack where the eye already is while
        // playing.
        div { class: "chat-panel",
            div { class: "chat-messages",
                if messages.is_empty() {
                    p { class: "chat-empty", "No messages yet" }
                }
                // Newest first in the DOM. `.chat-messages` is
                // `column-reverse`, which paints the first child
                // at the bottom *and* starts scrolled there —
                // so the latest message is in view without any
                // scrolling code, and stays in view as more
                // arrive.
                for message in messages.iter().rev() {
                    {
                        // The game's own entry has no sender.
                        let (sender, body) = match &message.content {
                            ChatContent::Posted { player, body } => (
                                Some(view
                                    .player(player)
                                    .map_or("Unknown", |player| player.display_name.as_str())),
                                body.clone(),
                            ),
                            content => (None, said_by_the_game(content).unwrap_or_default()),
                        };
                        let is_own = matches!(
                            &message.content,
                            ChatContent::Posted { player, .. } if viewer.as_ref() == Some(player)
                        );
                        // Each message ages on its own, against the shared
                        // visible-time clock: elapsed is how long *this* message
                        // has been in front of somebody. A later arrival no longer
                        // holds back an earlier one.
                        let elapsed = crate::app::CHAT_MESSAGE_ARRIVED_AT()
                            .get(&message.id)
                            .map(|arrived| {
                                (crate::app::CHAT_VISIBLE_MS() - arrived).max(0)
                            });
                        // Your own messages are never highlighted, however
                        // recently they were sent. The highlight means "this
                        // arrived for you"; you already know what you typed, or
                        // changed.
                        let is_unread = viewer
                            .as_ref()
                            .is_some_and(|viewer| message.is_received_by(viewer, &view.creator))
                            && elapsed.is_some_and(|e| {
                                e < crate::seen_clock::SEEN_AFTER_MS
                            });
                        let message_class = if is_own {
                            "chat-message chat-message-own"
                        } else if is_unread {
                            "chat-message chat-message-unread"
                        } else {
                            "chat-message"
                        };
                        let from_the_game = if sender.is_none() { " chat-message-game" } else { "" };
                        // The fade *is* this message's own clock made visible:
                        // same duration, paused by the same rule, and started with
                        // a negative delay equal to the time already spent — so a
                        // rebuilt element resumes where it was instead of
                        // announcing itself again.
                        let fade = format!(
                            "--chat-fade-duration: {}ms; --chat-fade-state: {}; --chat-fade-delay: -{}ms;",
                            crate::seen_clock::SEEN_AFTER_MS,
                            if crate::app::CHAT_IS_VISIBLE() { "running" } else { "paused" },
                            elapsed.unwrap_or(0),
                        );
                        rsx! {
                            div { key: "{message.id}", class: "{message_class}{from_the_game}", style: "{fade}",
                                if let Some(sender) = sender {
                                    span { class: "chat-message-sender", "{sender}" }
                                }
                                span { class: "chat-message-body", "{body}" }
                                span { class: "chat-message-time", "{format_relative_time(message.created_at)}" }
                            }
                        }
                    }
                }
            }
            div { class: "chat-composer",
                input {
                    class: "chat-input",
                    r#type: "text",
                    placeholder: "Say something...",
                    value: "{draft}",
                    oninput: move |event| client.set_chat_draft(&game, event.value()),
                    onkeydown: move |event| {
                        if event.key() == Key::Enter {
                            event.prevent_default();
                            client.chat();
                        }
                    },
                }
                button {
                    class: "toggle-button",
                    disabled: draft.trim().is_empty(),
                    onclick: move |_| client.chat(),
                    "Send"
                }
            }
        }
    }
}

/// Something done to a seat that asks first, because it cannot be taken back.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SeatAction {
    Remove(SeatId),
    Withdraw(SeatId),
    ForceResign(u8),
}

impl SeatAction {
    fn question(self) -> (&'static str, &'static str) {
        match self {
            Self::Remove(_) => (
                "Remove this player?",
                "They've already claimed this seat — removing it takes them out of the game entirely.",
            ),
            Self::Withdraw(_) => (
                "Withdraw from this seat?",
                "You'll give up your claim, and this seat closes. The creator can add another in its place.",
            ),
            Self::ForceResign(_) => (
                "Resign this player?",
                "They leave the game for good, and it ends if only one player is left — there's no undoing it.",
            ),
        }
    }

    fn message(self) -> GameMessage {
        match self {
            Self::Remove(seat) | Self::Withdraw(seat) => GameMessage::SeatWithdrawn { seat },
            Self::ForceResign(seat) => GameMessage::ForceResign { seat },
        }
    }
}

fn standing_label(standing: &Standing) -> Option<&'static str> {
    match standing {
        Standing::Invited(_) => Some("Invited — awaiting response"),
        Standing::Open => Some("Waiting for a player"),
        Standing::Claimed => Some("Joined"),
        Standing::Declined => Some("Declined"),
        Standing::Withdrawn => Some("Withdrawn"),
        Standing::Playing | Standing::Departed => None,
    }
}

/// Who is in the game, in turn order, how each is doing, and what the player
/// may do about each seat. A new game that only the page knows of has the same
/// table, so what is done to a seat is given to `on_change` as the message a
/// game would be sent.
#[component]
pub fn SeatTable(
    client: Client,
    /// `None` for a game that only the page knows of.
    game: Option<GameId>,
    status: GameStatus,
    seats: Vec<SeatRow>,
    variant: String,
    screen: Option<Screen>,
    is_creator: bool,
    /// While what was asked for may change which game this is.
    #[props(default)]
    is_fixed: bool,
    on_change: EventHandler<GameMessage>,
) -> Element {
    let mut confirming = use_signal(|| None::<SeatAction>);
    let viewer = client.viewer();
    let is_busy = client.is_loading() || is_fixed;
    let view = screen.as_ref().map(|screen| &screen.view);
    let names = short_names(&seats);
    let moves: &[MoveRecord] = screen
        .as_ref()
        .map_or(&[], |screen| screen.drawn.moves(&screen.view));
    let link_words = is_english_dictionary(&variant);
    let can_reorder = status == GameStatus::Waiting && is_creator && IS_ONLINE();
    let show_manage_column = matches!(status, GameStatus::Waiting | GameStatus::Active);
    let ids: Vec<SeatId> = seats.iter().map(|seat| seat.id).collect();

    let rows = seats.iter().zip(names).enumerate().map(|(place, (seat, name))| {
        let id = seat.id;
        let number = seat.number;
        let is_you = seat.is_held_by(viewer.as_ref());
        // A seat that has left stays in the table, greyed out, so that it still
        // shows who was in the game. How it left is in its last-move cell.
        let has_left = seat.standing == Standing::Departed || seat.is_spent();
        let row_class = match (is_you, has_left) {
            (true, true) => "player-table-you player-table-exited",
            (true, false) => "player-table-you",
            (false, true) => "player-table-exited",
            (false, false) => "",
        };
        let score = screen
            .as_ref()
            .and_then(|screen| screen.drawn.score(&screen.view, number))
            .unwrap_or(seat.score);
        let tiles = seat.tiles.filter(|_| status == GameStatus::Active);
        let cell = last_move_cell(moves, number);
        // Swapping places is swapping with the seat above or below, whatever
        // state either is in (GAME-9).
        let above = place.checked_sub(1).and_then(|place| ids.get(place)).copied();
        let below = ids.get(place + 1).copied();
        let swap = move |other: Option<SeatId>| {
            if let Some(other) = other {
                on_change.call(GameMessage::SeatsSwapped { a: id, b: other });
            }
        };
        let is_waiting = status == GameStatus::Waiting;
        // A game played out here offers what it did until its last move is drawn,
        // though it is over and would take none of it.
        let is_over = view.is_some_and(|view| view.status.is_over());
        let SeatOffers {
            accept: can_accept,
            decline: can_decline,
            remove: can_remove,
            withdraw: can_withdraw,
            force_resign,
        } = seat_offers(seat, status, viewer.as_ref(), is_creator);
        let can_force_resign = force_resign && view.is_some() && !is_over;
        // A claim is given up only once somebody else may have counted on it.
        let asks_first = seat.is_held() && game.is_some();
        let (accept, decline) = (game.clone(), game.clone());

        rsx! {
            tr { key: "{id.0}", class: "{row_class}",
                td {
                    if can_reorder {
                        span { class: "player-table-reorder",
                            button {
                                class: "player-table-reorder-button",
                                r#type: "button",
                                disabled: is_busy || above.is_none(),
                                title: "Move up (plays earlier)",
                                onclick: move |_| swap(above),
                                "▲"
                            }
                            button {
                                class: "player-table-reorder-button",
                                r#type: "button",
                                disabled: is_busy || below.is_none(),
                                title: "Move down (plays later)",
                                onclick: move |_| swap(below),
                                "▼"
                            }
                        }
                    }
                    if seat.is_bot {
                        span { class: "player-seat-icon", title: "Bot", "🤖" }
                        span { class: "player-seat-name player-seat-name-bot", "{name}" }
                    } else {
                        span { class: "player-seat-icon", title: "Human", "🙂" }
                        span { class: "player-seat-name player-seat-name-human", "{name}" }
                    }
                    if let Some(rating) = seat.rating {
                        span { class: "player-table-rating", " ({rating:.0})" }
                    }
                    if is_you {
                        span { class: "player-table-you-tag", " (you)" }
                    }
                    if let Some(tiles) = tiles {
                        span { class: "player-table-tiles", title: "Tiles on their rack",
                            if tiles == 1 { "1 tile" } else { "{tiles} tiles" }
                        }
                    }
                }
                td { class: "player-table-score", "{score}" }
                td { class: "player-table-time", {render_total_time(moves, number)} }
                td { {render_last_move(&cell, link_words)} }
                if show_manage_column {
                    td { class: "player-table-manage",
                        if is_waiting {
                            if let Some(label) = standing_label(&seat.standing) {
                                span { class: "player-table-invitation-status", "{label}" }
                            }
                        }
                        if can_accept {
                            button {
                                class: "toggle-button",
                                disabled: is_busy,
                                onclick: move |_| {
                                    if let Some(game) = accept.clone() {
                                        client.accept(game, id);
                                    }
                                },
                                "Accept"
                            }
                        }
                        if can_decline {
                            button {
                                class: "toggle-button toggle-button-muted",
                                disabled: is_busy,
                                onclick: move |_| {
                                    if let Some(game) = decline.clone() {
                                        client.decline(game, id);
                                    }
                                },
                                "Decline"
                            }
                        }
                        if can_remove {
                            button {
                                class: "toggle-button toggle-button-muted seat-draft-remove",
                                disabled: is_busy,
                                onclick: move |_| {
                                    let action = if is_you {
                                        SeatAction::Withdraw(id)
                                    } else {
                                        SeatAction::Remove(id)
                                    };
                                    if asks_first {
                                        confirming.set(Some(action));
                                    } else {
                                        // Nobody loses anything by it.
                                        on_change.call(action.message());
                                    }
                                },
                                "Remove"
                            }
                        }
                        if can_withdraw {
                            button {
                                class: "toggle-button toggle-button-muted",
                                disabled: is_busy,
                                onclick: move |_| confirming.set(Some(SeatAction::Withdraw(id))),
                                "Withdraw"
                            }
                        }
                        if can_force_resign {
                            button {
                                class: "toggle-button toggle-button-muted",
                                disabled: is_busy,
                                onclick: move |_| confirming.set(Some(SeatAction::ForceResign(number))),
                                "Force-resign"
                            }
                        }
                    }
                }
            }
        }
    });

    rsx! {
        table { class: "player-table",
            thead {
                tr {
                    th { "Player" }
                    th { "Score" }
                    th { "Time" }
                    th { "Last move" }
                    if show_manage_column {
                        th { class: "player-table-manage" }
                    }
                }
            }
            tbody { {rows} }
        }
        if let Some(action) = confirming() {
            Question {
                title: action.question().0,
                copy: action.question().1,
                yes: "Confirm",
                on_answer: move |is_yes| {
                    confirming.set(None);
                    if is_yes {
                        on_change.call(action.message());
                    }
                },
            }
        }
    }
}

/// Collins is an English dictionary — linking to it for a German or
/// Spanish word would send the reader to a lookup for a language it
/// doesn't cover. Both English editions' word lists (SOWPODS for official,
/// ENABLE2K for North American) are genuinely English; everything else
/// isn't.
///
/// Retired-aware, because this is asked about games that already exist: one
/// created under a since-withdrawn edition is still playable, and its words
/// are still English, so it should keep its links.
fn is_english_dictionary(variant: &str) -> bool {
    rules_shared::VariantRules::by_name_including_retired(variant)
        .is_some_and(|rules| matches!(rules.language.as_str(), "sowpods" | "enable2k"))
}

#[derive(Debug, Clone, PartialEq)]
enum LastMoveCell {
    None,
    Note {
        note: String,
        elapsed_us: Option<u64>,
    },
    Word {
        word: String,
        score_delta: i32,
        elapsed_us: Option<u64>,
    },
}

fn last_move_cell(moves: &[MoveRecord], seat: u8) -> LastMoveCell {
    match moves
        .iter()
        .rev()
        .find(|record| record.seat == seat && record.kind.is_turn())
    {
        None => LastMoveCell::None,
        Some(record) if record.kind == MoveKind::Place => LastMoveCell::Word {
            word: record.main_word.clone().unwrap_or_default(),
            score_delta: record.score_delta,
            elapsed_us: record.elapsed_us,
        },
        Some(record) => LastMoveCell::Note {
            note: action_note(record.kind).to_string(),
            elapsed_us: record.elapsed_us,
        },
    }
}

/// The move's own time, rendered right after its score — the per-move
/// counterpart to the total-time column, mirroring how move score sits with
/// total score. Nothing for a move without a captured time.
fn render_move_time(elapsed_us: Option<u64>) -> Element {
    match elapsed_us {
        Some(us) => rsx! {
            span { class: "player-table-move-time", " · {crate::time_format::format_move_time(us)}" }
        },
        None => rsx! {},
    }
}

fn render_last_move(cell: &LastMoveCell, link_words: bool) -> Element {
    match cell {
        LastMoveCell::None => rsx! {
            span { class: "player-table-last-move-empty", "—" }
        },
        LastMoveCell::Note { note, elapsed_us } => rsx! {
            span { class: "player-table-last-move-note", "{note}" }
            {render_move_time(*elapsed_us)}
        },
        LastMoveCell::Word {
            word,
            score_delta,
            elapsed_us,
        } => {
            let delta = *score_delta;
            let time = *elapsed_us;
            if link_words {
                let url = format!(
                    "https://www.collinsdictionary.com/dictionary/english/{}",
                    word.to_lowercase()
                );
                rsx! {
                    a {
                        class: "player-table-last-move-word",
                        href: "{url}",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        "{word}"
                    }
                    span { class: "player-table-last-move-score", " +{delta}" }
                    {render_move_time(time)}
                }
            } else {
                rsx! {
                    span { class: "player-table-last-move-word", "{word}" }
                    span { class: "player-table-last-move-score", " +{delta}" }
                    {render_move_time(time)}
                }
            }
        }
    }
}

/// Total time a seat has spent across all its timed moves (the total-time
/// counterpart to total score). `None` if none of its moves carry a time
/// (e.g. a pre-timing snapshot), so the column shows "—" rather than "0".
fn seat_total_time_us(moves: &[MoveRecord], seat: u8) -> Option<u64> {
    let times: Vec<u64> = moves
        .iter()
        .filter(|record| record.seat == seat)
        .filter_map(|record| record.elapsed_us)
        .collect();
    (!times.is_empty()).then(|| times.iter().sum())
}

fn render_total_time(moves: &[MoveRecord], seat: u8) -> Element {
    match seat_total_time_us(moves, seat) {
        Some(us) => rsx! { "{crate::time_format::format_move_time(us)}" },
        None => rsx! {
            span { class: "player-table-last-move-empty", "—" }
        },
    }
}

/// What stands in the last-move column for a turn with no word.
fn action_note(kind: MoveKind) -> &'static str {
    match kind {
        MoveKind::Place => "played",
        MoveKind::Pass => "passed",
        MoveKind::Exchange => "exchanged letters",
        MoveKind::Resign => "resigned",
        MoveKind::ForceResign => "resigned (forced)",
        MoveKind::Timeout => "retired (exceeded time limit)",
        MoveKind::RackAdjustment => "rack adjusted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_views::*;

    #[test]
    fn a_seats_last_move_and_total_time() {
        let timed = |seat, kind, score, us| MoveRecord {
            elapsed_us: Some(us),
            ..record(seat, kind, score)
        };
        let moves = [
            timed(0, MoveKind::Place, 10, 8_000_000),
            timed(1, MoveKind::Pass, 0, 500),
            MoveRecord {
                main_word: Some("DOG".to_string()),
                ..timed(0, MoveKind::Place, 8, 40_000)
            },
            record(0, MoveKind::RackAdjustment, -3),
        ];
        assert_eq!(
            last_move_cell(&moves, 0),
            LastMoveCell::Word {
                word: "DOG".to_string(),
                score_delta: 8,
                elapsed_us: Some(40_000),
            }
        );
        assert_eq!(
            last_move_cell(&moves, 1),
            LastMoveCell::Note {
                note: "passed".to_string(),
                elapsed_us: Some(500),
            }
        );
        assert_eq!(last_move_cell(&moves, 2), LastMoveCell::None);
        assert_eq!(seat_total_time_us(&moves, 0), Some(8_040_000));
        assert_eq!(seat_total_time_us(&moves, 2), None);
    }

    #[test]
    fn only_english_editions_link_to_an_english_dictionary() {
        assert!(is_english_dictionary("official"));
        assert!(is_english_dictionary("north_american"));
        // Retired, but games created under it still link their words.
        assert!(is_english_dictionary("wordfeud"));
        assert!(!is_english_dictionary("german"));
        assert!(!is_english_dictionary("spanish"));
        assert!(!is_english_dictionary("not-a-real-edition"));
    }
}
