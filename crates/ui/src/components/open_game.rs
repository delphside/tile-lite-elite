use dioxus::prelude::*;
use game_wire::{
    GameMessage, GameStatus, GameView, MoveKind, MoveRecord, NewSeat, PlayerId, SeatId,
};

use crate::app::IS_ONLINE;
use crate::client::Client;
use crate::components::games_panel::DEFAULT_ENGINE_ID;
use crate::components::name_input::NameAutocompleteInput;
use crate::seats::{
    GameRow, Standing, hide_messages, is_member, seats_of, short_names, start_waits_for,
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
    /// Held by the panel, so that a message part typed outlives this.
    chat_draft: Signal<String>,
) -> Element {
    let mut confirming_abort = use_signal(|| false);
    let viewer = client.viewer();
    let is_loading = client.is_loading();
    let status = screen.as_ref().map_or(game.status, Screen::status);
    let view = screen.as_ref().map(|screen| screen.view.clone());
    // Only the game's own state says who made it, so nothing is offered to its
    // creator until that is here.
    let is_creator = viewer.is_some() && view.as_ref().map(|view| &view.creator) == viewer.as_ref();
    let seats = view.as_ref().map_or_else(|| game.seats.clone(), seats_of);
    let waits_for = start_waits_for(&seats);
    let chat = view.clone().filter(|view| is_member(view, viewer.as_ref()));
    // A game played out here is not over until its last move has been drawn.
    let is_drawn = view.as_ref().map(|view| view.status) == Some(status);
    let to_hide = view.clone().filter(|view| {
        is_drawn
            && viewer
                .as_ref()
                .is_some_and(|viewer| !hide_messages(view, viewer).is_empty())
    });
    // Everybody in the game knows who may read its chat, a creator with no seat
    // included (GAME-12).
    let creator = view.as_ref().and_then(|view| {
        let creator = view.player(&view.creator)?;
        Some(creator.display_name.clone())
    });

    rsx! {
        div { class: "games-panel-detail",
            SeatTable { client, game: game.clone(), screen: screen.clone() }
            if let Some(creator) = creator {
                p { class: "games-panel-hint game-creator", "Created by {creator}" }
            }
            if status == GameStatus::Waiting && is_creator {
                AddSeat { client }
            }
            if status == GameStatus::Waiting {
                div { class: "game-builder-add-row",
                    button {
                        class: "toggle-button",
                        disabled: is_loading || !(IS_ONLINE() && waits_for.is_none() && is_creator),
                        onclick: move |_| client.send(GameMessage::Start),
                        "Start"
                    }
                    if let Some(waits_for) = &waits_for {
                        span { class: "games-panel-hint", "{waits_for}" }
                    } else if !is_creator {
                        span { class: "games-panel-hint", "Only the creator can start" }
                    }
                }
            }
            if is_creator && view.as_ref().is_some_and(|view| !view.status.is_over()) {
                div { class: "game-builder-add-row",
                    button {
                        class: "toggle-button toggle-button-muted",
                        disabled: is_loading,
                        onclick: move |_| confirming_abort.set(true),
                        "Abort game"
                    }
                }
            }
            if let Some(view) = to_hide {
                div { class: "game-builder-add-row",
                    button {
                        class: "toggle-button toggle-button-muted",
                        disabled: is_loading,
                        onclick: move |_| client.hide(view.clone()),
                        "Remove"
                    }
                }
            }
            if confirming_abort() {
                div { class: "modal-backdrop",
                    div { class: "modal-card",
                        h2 { class: "modal-title", "Abort this game?" }
                        p { class: "modal-copy",
                            "This ends the game for everyone right away and can't be undone. It won't affect anyone's rating."
                        }
                        div { class: "modal-actions",
                            button {
                                class: "toggle-button toggle-button-muted",
                                onclick: move |_| confirming_abort.set(false),
                                "Cancel"
                            }
                            button {
                                class: "toggle-button",
                                onclick: move |_| {
                                    confirming_abort.set(false);
                                    client.send(GameMessage::Abort);
                                },
                                "Abort game"
                            }
                        }
                    }
                }
            }
            if let Some(view) = chat {
                Chat { client, view, chat_draft }
            }
        }
    }
}

/// The game's messages, and the field for another.
#[component]
fn Chat(client: Client, view: GameView, chat_draft: Signal<String>) -> Element {
    let viewer = client.viewer();
    let messages = &view.messages;
    let mut chat_draft = chat_draft;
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
                        let sender = view
                            .player(&message.player)
                            .map_or("Unknown", |player| player.display_name.as_str());
                    let is_own = viewer.as_ref() == Some(&message.player);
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
                        // arrived for you"; you already know what you typed.
                        let is_unread = !is_own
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
                            div { key: "{message.id}", class: "{message_class}", style: "{fade}",
                                span { class: "chat-message-sender", "{sender}" }
                                span { class: "chat-message-body", "{message.body}" }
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
                    value: "{chat_draft}",
                    oninput: move |event| chat_draft.set(event.value()),
                    onkeydown: move |event| {
                        if event.key() == Key::Enter {
                            event.prevent_default();
                            let body = chat_draft().trim().to_string();
                            if !body.is_empty() {
                                chat_draft.set(String::new());
                                client.chat(body);
                            }
                        }
                    },
                }
                button {
                    class: "toggle-button",
                    disabled: chat_draft().trim().is_empty(),
                    onclick: move |_| {
                        let body = chat_draft().trim().to_string();
                        if !body.is_empty() {
                            chat_draft.set(String::new());
                            client.chat(body);
                        }
                    },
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
        Standing::Spent => Some("Declined or withdrawn"),
        Standing::Claimed | Standing::Playing | Standing::Departed => None,
    }
}

/// Who is in the game, in turn order, how each is doing, and what the player
/// may do about each seat.
#[component]
fn SeatTable(client: Client, game: GameRow, screen: Option<Screen>) -> Element {
    let mut confirming = use_signal(|| None::<SeatAction>);
    let viewer = client.viewer();
    let is_busy = client.is_loading();
    let view = screen.as_ref().map(|screen| &screen.view);
    let is_creator = viewer.is_some() && view.map(|view| &view.creator) == viewer.as_ref();
    let status = screen.as_ref().map_or(game.status, Screen::status);
    let seats = view.map_or_else(|| game.seats.clone(), seats_of);
    let names = short_names(&seats);
    let moves: &[MoveRecord] = screen
        .as_ref()
        .map_or(&[], |screen| screen.drawn.moves(&screen.view));
    let link_words = is_english_dictionary(&game.variant);
    let can_reorder = status == GameStatus::Waiting && is_creator && IS_ONLINE();
    let show_manage_column = matches!(status, GameStatus::Waiting | GameStatus::Active);
    let ids: Vec<SeatId> = seats.iter().map(|seat| seat.id).collect();

    let rows = seats.iter().zip(names).enumerate().map(|(place, (seat, name))| {
        let id = seat.id;
        let number = seat.number;
        let is_you = seat.is_held_by(viewer.as_ref());
        // A seat that has left stays in the table, greyed out, so that it still
        // shows who was in the game. How it left is in its last-move cell.
        let has_left = matches!(seat.standing, Standing::Departed | Standing::Spent);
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
                client.send(GameMessage::SeatsSwapped { a: id, b: other });
            }
        };
        let is_waiting = status == GameStatus::Waiting;
        let is_invited = is_waiting && seat.invites(viewer.as_ref());
        // The creator adds a seat of their own rather than taking an open one.
        let is_open = is_waiting && viewer.is_some() && !is_creator && seat.standing == Standing::Open;
        let can_remove = is_waiting && is_creator && !is_you && seat.standing != Standing::Spent;
        let can_withdraw = is_waiting && is_you;
        let can_force_resign = view.is_some_and(|view| view.status == GameStatus::Active)
            && is_creator
            && !is_you
            && seat.standing == Standing::Playing;
        let is_claimed = seat.is_held();
        let (accept, decline) = (game.id.clone(), game.id.clone());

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
                        if is_invited || is_open {
                            button {
                                class: "toggle-button",
                                disabled: is_busy,
                                onclick: move |_| client.accept(accept.clone(), id),
                                "Accept"
                            }
                        }
                        if is_invited {
                            button {
                                class: "toggle-button toggle-button-muted",
                                disabled: is_busy,
                                onclick: move |_| client.decline(decline.clone(), id),
                                "Reject"
                            }
                        }
                        if can_remove {
                            button {
                                class: "toggle-button toggle-button-muted seat-draft-remove",
                                disabled: is_busy,
                                onclick: move |_| {
                                    let action = SeatAction::Remove(id);
                                    if is_claimed {
                                        confirming.set(Some(action));
                                    } else {
                                        // Nobody loses anything by it.
                                        client.send(action.message());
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
            div { class: "modal-backdrop",
                div { class: "modal-card",
                    h2 { class: "modal-title", "{action.question().0}" }
                    p { class: "modal-copy", "{action.question().1}" }
                    div { class: "modal-actions",
                        button {
                            class: "toggle-button toggle-button-muted",
                            onclick: move |_| confirming.set(None),
                            "Cancel"
                        }
                        button {
                            class: "toggle-button",
                            onclick: move |_| {
                                confirming.set(None);
                                client.send(action.message());
                            },
                            "Confirm"
                        }
                    }
                }
            }
        }
    }
}

/// The kinds of seat a creator can add to a game that has not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddedSeat {
    Named,
    Open,
    Email,
    Bot,
    Own,
}

impl AddedSeat {
    const ALL: [(Self, &'static str, &'static str); 5] = [
        (Self::Named, "named", "Invite by name"),
        (Self::Open, "open", "Open seat (any player may claim)"),
        (Self::Email, "email", "Invite by email"),
        (Self::Bot, "engine", "Bot (Greedy)"),
        (Self::Own, "own", "A seat for yourself"),
    ];

    fn value(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(kind, ..)| *kind == self)
            .map_or("", |(_, value, _)| value)
    }

    fn of(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(_, known, _)| *known == value)
            .map(|(kind, ..)| *kind)
    }

    /// The seat to ask the server for, or `None` while a name or an address is
    /// still wanted.
    fn new_seat(self, typed: &str) -> Option<NewSeat> {
        let typed = typed.trim().to_string();
        match self {
            Self::Named => (!typed.is_empty()).then_some(NewSeat::ByName {
                display_name: typed,
            }),
            Self::Email => (!typed.is_empty()).then_some(NewSeat::ByEmail { email: typed }),
            Self::Open => Some(NewSeat::Open),
            Self::Own => Some(NewSeat::Own),
            Self::Bot => Some(NewSeat::Bot {
                player: PlayerId(DEFAULT_ENGINE_ID.to_string()),
            }),
        }
    }
}

/// Adds a seat to a game that has not started. An invited seat's invitation is
/// sent with it.
#[component]
fn AddSeat(client: Client) -> Element {
    let mut kind = use_signal(|| AddedSeat::Named);
    let mut name = use_signal(String::new);
    let is_busy = client.is_loading();
    let can_submit = !is_busy && kind().new_seat(&name()).is_some();
    // A real `<form>` rather than per-input `onkeydown`, so Enter works from the
    // name field, the email field, and the picker — and for the reason
    // `auth_panel` documents: a browser autofill selection dispatches a
    // keydown-shaped event with `.key` undefined, and Dioxus marshalling that
    // missing key threw mid-render and wedged the runtime. An email input is
    // exactly what a browser offers to autofill, so a keydown handler here
    // would be inviting that back.
    rsx! {
        form {
            class: "game-builder-add-row",
            // Stops the native submit's page reload: dioxus 0.7 prevents
            // the default only when the handler asks. See auth_panel.
            onsubmit: move |event: FormEvent| {
                event.prevent_default();
                if let Some(seat) = kind().new_seat(&name()).filter(|_| can_submit) {
                    client.send(GameMessage::SeatAdded { seat });
                    name.set(String::new());
                }
            },
            select {
                value: kind().value(),
                onchange: move |event| {
                    if let Some(chosen) = AddedSeat::of(&event.value()) {
                        kind.set(chosen);
                    }
                },
                for (_, value, label) in AddedSeat::ALL {
                    option { value, "{label}" }
                }
            }
            if kind() == AddedSeat::Named {
                NameAutocompleteInput {
                    value: name(),
                    on_change: move |value| name.set(value),
                    server_url: (client.server_url)(),
                    token: client.token(),
                    placeholder: "Player to invite".to_string(),
                }
            } else if kind() == AddedSeat::Email {
                input {
                    class: "seat-draft-name-input",
                    r#type: "email",
                    placeholder: "Email to invite",
                    value: "{name}",
                    oninput: move |event| name.set(event.value()),
                }
            }
            button {
                class: "toggle-button toggle-button-muted",
                disabled: !can_submit,
                r#type: "submit",
                "+ Add seat"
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
    fn a_seat_is_asked_for_once_it_says_who_it_is_for() {
        for (kind, typed, expected) in [
            (AddedSeat::Named, "  ", None),
            (
                AddedSeat::Named,
                " Bob ",
                Some(NewSeat::ByName {
                    display_name: "Bob".to_string(),
                }),
            ),
            (AddedSeat::Email, "", None),
            (
                AddedSeat::Email,
                "a@example.test",
                Some(NewSeat::ByEmail {
                    email: "a@example.test".to_string(),
                }),
            ),
            (AddedSeat::Open, "", Some(NewSeat::Open)),
            (AddedSeat::Own, "", Some(NewSeat::Own)),
            (
                AddedSeat::Bot,
                "",
                Some(NewSeat::Bot {
                    player: PlayerId(DEFAULT_ENGINE_ID.to_string()),
                }),
            ),
        ] {
            assert_eq!(kind.new_seat(typed), expected, "{kind:?} {typed:?}");
        }
        for (kind, value, _) in AddedSeat::ALL {
            assert_eq!(AddedSeat::of(value), Some(kind));
            assert_eq!(kind.value(), value);
        }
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
