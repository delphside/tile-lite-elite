use std::collections::HashMap;

use api::game::GameRelationship;
use api::{CreateSeatRequest, SeatClaim, SeatKind};
use dioxus::prelude::*;
use game_wire::GameStatus;

use crate::client::{Client, use_held};
use crate::components::name_input::NameAutocompleteInput;
use crate::components::open_game::OpenGame;
use crate::edition_label::edition_label;
use crate::seats::{
    GameList, GameRow, OpenSeatRow, Standing, only_invitation, seats_of, start_waits_for,
};
use crate::time_format::format_relative_time;

pub(crate) const DEFAULT_ENGINE_ID: &str = "greedy-v1";

/// Whole hours in a move time limit, rounded down. The form takes its default
/// and bounds from the server's own limits (`api::settings`) through this, so
/// it refuses what the server would rather than sending it and reporting the
/// refusal afterwards; that holds while the limits are whole hours.
fn hours_from_seconds(seconds: u64) -> u32 {
    (seconds / 3600) as u32
}

/// One-click starting shapes for the draft table below — each seeds
/// `include_creator`/`additional_seats` with a starting roster that's still
/// fully editable before you click Invite (see `preset_draft`), including
/// the edition picker — every preset just prepopulates a starting point,
/// it doesn't restrict what the draft can become.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NewGameKind {
    VsEngine,
    VsFriend,
    VsHuman,
    EngineVsEngine,
}

/// What the seat-builder table emits on submit — already fully resolved
/// into `CreateSeatRequest`s (the "you" seat's display name is filled in
/// here, since only this component knows the draft rows), so the caller
/// just POSTs it as-is.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomGameSubmission {
    pub seats: Vec<CreateSeatRequest>,
    pub move_time_limit_seconds: Option<u64>,
    /// The builder's own open flag, so the caller can close it once the
    /// server has accepted the game and not before. Closing it on submit
    /// dismissed the form whatever happened next, so a refusal surfaced as an
    /// error against whichever game happened to be selected — and the values
    /// that caused it were gone.
    pub draft_open: Signal<bool>,
    /// The edition to create the game under (e.g. "official",
    /// "north_american") — `None` lets the server fall back to its own
    /// default ("official").
    pub variant: Option<String>,
    /// True when every seat is already resolved (no invitation left to wait
    /// on) — the roster the "Start" label (as opposed to "Invite") promised.
    /// The caller should immediately call the start endpoint too, rather
    /// than leaving the game sitting in `Waiting` behind a second,
    /// redundant "Start" click.
    pub start_immediately: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdditionalSeatKind {
    Named,
    Open,
    Email,
    Engine,
}

#[derive(Debug, Clone, PartialEq)]
struct AdditionalSeatDraft {
    kind: AdditionalSeatKind,
    /// The invitee's display name for `Named` rows, or the join-link
    /// address for `Email` rows; ignored otherwise.
    name: String,
}

/// The starting roster for each quick-preset button: whether "you" are
/// seated, plus the other seats. Pure and separate from `build_seats` so
/// both halves (seeding the draft, resolving it to a request) are testable
/// without a running component.
fn preset_draft(kind: NewGameKind) -> (bool, Vec<AdditionalSeatDraft>) {
    match kind {
        NewGameKind::VsEngine => (
            true,
            vec![AdditionalSeatDraft {
                kind: AdditionalSeatKind::Engine,
                name: String::new(),
            }],
        ),
        NewGameKind::VsFriend => (
            true,
            vec![AdditionalSeatDraft {
                kind: AdditionalSeatKind::Named,
                name: String::new(),
            }],
        ),
        NewGameKind::VsHuman => (
            true,
            vec![AdditionalSeatDraft {
                kind: AdditionalSeatKind::Open,
                name: String::new(),
            }],
        ),
        NewGameKind::EngineVsEngine => (
            false,
            vec![
                AdditionalSeatDraft {
                    kind: AdditionalSeatKind::Engine,
                    name: String::new(),
                },
                AdditionalSeatDraft {
                    kind: AdditionalSeatKind::Engine,
                    name: String::new(),
                },
            ],
        ),
    }
}

/// One row of the draft roster as actually displayed — "you" (the creator)
/// interleaved with the other seats at whatever position `creator_position`
/// puts them, rather than always pinned first. `Seat` carries its index
/// into `additional_seats` so editing/removing can address it directly.
#[derive(Debug, Clone, PartialEq)]
enum DraftRow {
    You,
    Seat(usize, AdditionalSeatDraft),
}

fn draft_rows(
    include_creator: bool,
    creator_position: usize,
    additional: &[AdditionalSeatDraft],
) -> Vec<DraftRow> {
    let mut rows: Vec<DraftRow> = additional
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, draft)| DraftRow::Seat(index, draft))
        .collect();
    if include_creator {
        rows.insert(creator_position.min(rows.len()), DraftRow::You);
    }
    rows
}

/// Swaps two display positions in the drafted roster (an up/down button in
/// the draft table) and reports back the only two pieces of state that
/// actually need to change — `draft_rows` above is always recomputed fresh
/// from `creator_position`/`additional_seats`, so this doesn't touch
/// `include_creator` at all; "you" stays included, just possibly at a new
/// position. Out-of-range indices (nothing to swap, e.g. already at an
/// edge) are a no-op.
fn swap_draft_rows(
    include_creator: bool,
    creator_position: usize,
    additional: &[AdditionalSeatDraft],
    a: usize,
    b: usize,
) -> (usize, Vec<AdditionalSeatDraft>) {
    let mut rows = draft_rows(include_creator, creator_position, additional);
    if a < rows.len() && b < rows.len() {
        rows.swap(a, b);
    }
    let new_creator_position = rows
        .iter()
        .position(|row| matches!(row, DraftRow::You))
        .unwrap_or(0);
    let new_additional = rows
        .into_iter()
        .filter_map(|row| match row {
            DraftRow::Seat(_, draft) => Some(draft),
            DraftRow::You => None,
        })
        .collect();
    (new_creator_position, new_additional)
}

/// Seeds the draft signals from a preset and opens the draft view. A plain
/// function (rather than a closure captured by multiple buttons) sidesteps
/// the `FnMut`-borrow ambiguity of sharing one closure across several
/// `onclick` handlers — each button just calls this directly with its own
/// `NewGameKind` and the (`Copy`) signals.
fn start_draft(
    kind: NewGameKind,
    mut include_creator: Signal<bool>,
    mut creator_position: Signal<usize>,
    mut additional_seats: Signal<Vec<AdditionalSeatDraft>>,
    mut time_limit_hours: Signal<String>,
    mut drafting: Signal<bool>,
    mut variant: Signal<String>,
) {
    let (creator, seats) = preset_draft(kind);
    include_creator.set(creator);
    creator_position.set(0);
    additional_seats.set(seats);
    time_limit_hours
        .set(hours_from_seconds(api::settings::DEFAULT_MOVE_TIME_LIMIT_SECONDS).to_string());
    variant.set("official".to_string());
    drafting.set(true);
}

/// Resolves a draft roster into `CreateSeatRequest`s ready to POST — the
/// creator's own seat lands at `creator_position` among `additional`
/// (clamped to a valid index) rather than always first, so a draft where
/// "you" was moved down actually submits with that turn order.
fn build_seats(
    include_creator: bool,
    creator_position: usize,
    additional: &[AdditionalSeatDraft],
    my_display_name: Option<&str>,
) -> Vec<CreateSeatRequest> {
    let creator_seat = || CreateSeatRequest {
        kind: SeatKind::Human,
        display_name: my_display_name.unwrap_or("Player 1").to_string(),
        engine_id: None,
        claim: Some(SeatClaim::Creator),
    };
    let insert_at = creator_position.min(additional.len());
    let mut seats = Vec::new();
    if include_creator && insert_at == 0 {
        seats.push(creator_seat());
    }
    let engine_count = additional
        .iter()
        .filter(|seat| seat.kind == AdditionalSeatKind::Engine)
        .count();
    let mut engine_index = 0;
    for (index, draft) in additional.iter().enumerate() {
        seats.push(match draft.kind {
            AdditionalSeatKind::Named => CreateSeatRequest {
                kind: SeatKind::Human,
                display_name: draft.name.trim().to_string(),
                engine_id: None,
                claim: Some(SeatClaim::Named {
                    display_name: draft.name.trim().to_string(),
                }),
            },
            AdditionalSeatKind::Open => CreateSeatRequest {
                kind: SeatKind::Human,
                display_name: "Open seat".to_string(),
                engine_id: None,
                claim: Some(SeatClaim::Open),
            },
            AdditionalSeatKind::Email => CreateSeatRequest {
                kind: SeatKind::Human,
                display_name: draft.name.trim().to_string(),
                engine_id: None,
                claim: Some(SeatClaim::Email {
                    email: draft.name.trim().to_string(),
                }),
            },
            AdditionalSeatKind::Engine => {
                engine_index += 1;
                let label = if engine_count > 1 {
                    format!("Greedy {engine_index}")
                } else {
                    "Greedy".to_string()
                };
                CreateSeatRequest {
                    kind: SeatKind::Engine,
                    display_name: label,
                    engine_id: Some(DEFAULT_ENGINE_ID.to_string()),
                    claim: None,
                }
            }
        });
        if include_creator && index + 1 == insert_at {
            seats.push(creator_seat());
        }
    }
    seats
}

/// The player's games, the seats anybody may take, and the form for a new
/// game.
#[component]
pub fn GamesPanel(
    client: Client,
    /// game_id -> the `created_at` of the last chat message this device has
    /// seen for that game — see `crate::local_storage::StoredChatWatermarks`.
    /// Used only to decide whether to show the unread-mail icon in the list.
    chat_watermarks: HashMap<String, i64>,
) -> Element {
    let my_display_name = client
        .session
        .read()
        .as_ref()
        .map(|session| session.display_name.clone());
    let is_loading = client.is_loading();
    let server_url = (client.server_url)();
    let token = client.token();
    let mut drafting = use_held(|| false);
    let chat_draft = use_signal(String::new);
    let mut include_creator = use_signal(|| true);
    let mut creator_position = use_signal(|| 0usize);
    let mut additional_seats = use_signal(Vec::<AdditionalSeatDraft>::new);
    // Held as the text in the box rather than a parsed number, so what is
    // shown is always what will be sent. Parsing on every keystroke and
    // keeping the last good value meant a box reading 0 submitted the default.
    let mut time_limit_hours = use_signal(|| {
        hours_from_seconds(api::settings::DEFAULT_MOVE_TIME_LIMIT_SECONDS).to_string()
    });
    let mut variant = use_signal(|| "official".to_string());
    let can_create = my_display_name.is_some();

    let GameList { games, open_seats } = (client.games)();
    let nothing_listed = games.is_empty() && open_seats.is_empty();
    let section = |title: &'static str, belongs: fn(GameRelationship) -> bool| {
        let rows: Vec<GameRow> = games
            .iter()
            .filter(|game| belongs(game.relationship))
            .cloned()
            .collect();
        rsx! {
            if !rows.is_empty() {
                div { class: "games-list-section",
                    h3 { class: "games-list-section-title", "{title}" }
                    div { class: "games-list",
                        for game in rows {
                            GameEntry {
                                key: "{game.id.0}",
                                client,
                                has_unread: has_unread_chat(&game, &chat_watermarks),
                                game,
                                drafting,
                                chat_draft,
                            }
                        }
                    }
                }
            }
        }
    };

    // "You" interleaved with the other seats at whatever position you've
    // been moved to — see `draft_rows`. Reorder buttons work purely by
    // swapping display positions and reading the result back into
    // `creator_position`/`additional_seats`, so they apply uniformly to
    // every row, "you" included, regardless of which preset button opened
    // this draft (even a one-click "vs Engine"/"Bot Showdown" game gets a
    // chance to reorder here, since it's the one screen every game — not
    // just ones waiting on an invitation — passes through before it's
    // created).
    let rows_for_render = draft_rows(include_creator(), creator_position(), &additional_seats());
    let last_row_position = rows_for_render.len().saturating_sub(1);
    let draft_row_elements = rows_for_render
        .into_iter()
        .enumerate()
        .map(|(position, row)| {
            let reorder = rsx! {
                span { class: "player-table-reorder",
                    button {
                        class: "player-table-reorder-button",
                        r#type: "button",
                        disabled: position == 0,
                        title: "Move up (plays earlier)",
                        onclick: move |_| {
                            let (new_position, new_seats) = swap_draft_rows(
                                include_creator(),
                                creator_position(),
                                &additional_seats(),
                                position,
                                position.saturating_sub(1),
                            );
                            creator_position.set(new_position);
                            additional_seats.set(new_seats);
                        },
                        "▲"
                    }
                    button {
                        class: "player-table-reorder-button",
                        r#type: "button",
                        disabled: position >= last_row_position,
                        title: "Move down (plays later)",
                        onclick: move |_| {
                            let (new_position, new_seats) = swap_draft_rows(
                                include_creator(),
                                creator_position(),
                                &additional_seats(),
                                position,
                                position + 1,
                            );
                            creator_position.set(new_position);
                            additional_seats.set(new_seats);
                        },
                        "▼"
                    }
                }
            };
            // Seat rows key on their index, so this one needs a key that cannot
            // collide with one. dioxus 0.7 rejects a literal key, so it is a
            // binding.
            let you_row_key = "you";
            match row {
                DraftRow::You => rsx! {
                    tr { key: "{you_row_key}",
                        td { {reorder} "{my_display_name.clone().unwrap_or_default()} (you)" }
                        td { "Human" }
                        td {
                            button {
                                class: "toggle-button toggle-button-muted seat-draft-remove",
                                onclick: move |_| include_creator.set(false),
                                "Remove"
                            }
                        }
                    }
                },
                DraftRow::Seat(index, draft) => rsx! {
                    tr { key: "{index}",
                        td { class: "seat-draft-name-cell",
                            {reorder}
                            if draft.kind == AdditionalSeatKind::Named {
                                NameAutocompleteInput {
                                    value: draft.name.clone(),
                                    on_change: move |value| {
                                        additional_seats.with_mut(|seats| {
                                            if let Some(seat) = seats.get_mut(index) {
                                                seat.name = value;
                                            }
                                        });
                                    },
                                    server_url: server_url.clone(),
                                    token: token.clone(),
                                    placeholder: "Player to invite".to_string(),
                                }
                            } else if draft.kind == AdditionalSeatKind::Email {
                                input {
                                    class: "seat-draft-name-input",
                                    r#type: "email",
                                    placeholder: "Email to invite",
                                    value: "{draft.name}",
                                    oninput: move |event| {
                                        additional_seats.with_mut(|seats| {
                                            if let Some(seat) = seats.get_mut(index) {
                                                seat.name = event.value();
                                            }
                                        });
                                    },
                                }
                            } else {
                                "{seat_draft_label(draft.kind)}"
                            }
                        }
                        td { "{seat_draft_kind_label(draft.kind)}" }
                        td {
                            button {
                                class: "toggle-button toggle-button-muted seat-draft-remove",
                                onclick: move |_| {
                                    additional_seats.with_mut(|seats| {
                                        if index < seats.len() {
                                            seats.remove(index);
                                        }
                                    });
                                },
                                "Remove"
                            }
                        }
                    }
                },
            }
        });

    let min_time_limit_hours = hours_from_seconds(api::settings::MIN_MOVE_TIME_LIMIT_SECONDS);
    let max_time_limit_hours = hours_from_seconds(api::settings::MAX_MOVE_TIME_LIMIT_SECONDS);
    let time_limit_hours_value = time_limit_hours()
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|hours| (min_time_limit_hours..=max_time_limit_hours).contains(hours));

    let can_submit_builder = additional_seats().iter().all(|seat| {
        !matches!(
            seat.kind,
            AdditionalSeatKind::Named | AdditionalSeatKind::Email
        ) || !seat.name.trim().is_empty()
    }) && (include_creator() || !additional_seats().is_empty())
        && time_limit_hours_value.is_some();

    // A draft with only engine seats (plus optionally you) has nobody left
    // to hear from — creating it lands straight on "Ready to start" with
    // no invitation in flight, so the button says so instead of "Invite".
    let needs_invitations = additional_seats().iter().any(|seat| {
        matches!(
            seat.kind,
            AdditionalSeatKind::Named | AdditionalSeatKind::Open | AdditionalSeatKind::Email
        )
    });
    let submit_label = if needs_invitations { "Invite" } else { "Start" };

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
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| start_draft(NewGameKind::VsFriend, include_creator, creator_position, additional_seats, time_limit_hours, drafting, variant),
                        "Play Friend"
                    }
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| start_draft(NewGameKind::VsHuman, include_creator, creator_position, additional_seats, time_limit_hours, drafting, variant),
                        "Play Stranger"
                    }
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| start_draft(NewGameKind::VsEngine, include_creator, creator_position, additional_seats, time_limit_hours, drafting, variant),
                        "Play Greedy Bot"
                    }
                    button {
                        class: "toggle-button",
                        disabled: is_loading,
                        onclick: move |_| start_draft(NewGameKind::EngineVsEngine, include_creator, creator_position, additional_seats, time_limit_hours, drafting, variant),
                        "Bot Showdown!"
                    }
                    button {
                        class: "toggle-button toggle-button-muted",
                        disabled: is_loading,
                        onclick: move |_| start_draft(NewGameKind::VsHuman, include_creator, creator_position, additional_seats, time_limit_hours, drafting, variant),
                        "New Custom Game..."
                    }
                }

                if drafting() {
                    div { class: "games-panel-detail game-builder",
                        div { class: "game-row-top",
                            span { class: "game-status-badge game-status-new", "New" }
                        }
                        table { class: "player-table player-table-draft",
                            thead {
                                tr {
                                    th { "Player" }
                                    th { "Kind" }
                                    th {}
                                }
                            }
                            tbody { {draft_row_elements} }
                        }
                        if !include_creator() {
                            button {
                                class: "toggle-button toggle-button-muted",
                                onclick: move |_| include_creator.set(true),
                                "+ Add yourself as a player"
                            }
                        }
                        div { class: "game-builder-add-row",
                            button {
                                class: "toggle-button toggle-button-muted",
                                onclick: move |_| {
                                    additional_seats.with_mut(|seats| seats.push(AdditionalSeatDraft { kind: AdditionalSeatKind::Named, name: String::new() }));
                                },
                                "+ Invite by name"
                            }
                            button {
                                class: "toggle-button toggle-button-muted",
                                onclick: move |_| {
                                    additional_seats.with_mut(|seats| seats.push(AdditionalSeatDraft { kind: AdditionalSeatKind::Open, name: String::new() }));
                                },
                                "+ Open seat"
                            }
                            button {
                                class: "toggle-button toggle-button-muted",
                                onclick: move |_| {
                                    additional_seats.with_mut(|seats| seats.push(AdditionalSeatDraft { kind: AdditionalSeatKind::Email, name: String::new() }));
                                },
                                "+ Invite by email"
                            }
                            button {
                                class: "toggle-button toggle-button-muted",
                                onclick: move |_| {
                                    additional_seats.with_mut(|seats| seats.push(AdditionalSeatDraft { kind: AdditionalSeatKind::Engine, name: String::new() }));
                                },
                                "+ Bot"
                            }
                        }
                        div { class: "game-builder-variant",
                            label { "Edition: " }
                            select {
                                value: "{variant()}",
                                onchange: move |event| variant.set(event.value()),
                                for name in rules_shared::VariantRules::EDITION_NAMES {
                                    option { value: "{name}", "{edition_label(name)}" }
                                }
                            }
                        }
                        div { class: "game-builder-time-limit",
                            label { "Time per move (hours): " }
                            input {
                                r#type: "number",
                                min: "{min_time_limit_hours}",
                                max: "{max_time_limit_hours}",
                                class: "seat-draft-name-input",
                                value: "{time_limit_hours()}",
                                oninput: move |event| time_limit_hours.set(event.value()),
                            }
                            if time_limit_hours_value.is_none() {
                                div { class: "seat-draft-hint",
                                    "Between {min_time_limit_hours} and {max_time_limit_hours} hours ({max_time_limit_hours / 24} days)."
                                }
                            }
                        }
                        div { class: "game-builder-add-row",
                            button {
                                class: "toggle-button",
                                disabled: is_loading || !can_submit_builder,
                                onclick: move |_| {
                                    let seats = build_seats(include_creator(), creator_position(), &additional_seats(), my_display_name.as_deref());
                                    client.create_game(CustomGameSubmission {
                                        seats,
                                        move_time_limit_seconds: time_limit_hours_value
                                            .map(|hours| hours as u64 * 3600),
                                        draft_open: drafting,
                                        variant: Some(variant()),
                                        start_immediately: !needs_invitations,
                                    });
                                },
                                "{submit_label}"
                            }
                            button {
                                class: "toggle-button toggle-button-muted",
                                onclick: move |_| drafting.set(false),
                                "Cancel"
                            }
                        }
                    }
                }
            } else {
                p { class: "empty-copy", "Sign in to create or join games." }
            }

            if nothing_listed {
                p { class: "empty-copy", "No games yet." }
            }
            {section("Your turn", |r| r == GameRelationship::YourTurn)}
            // A game you created and hold no seat in is yours to watch and
            // manage, so it is listed with the ones you play.
            {section("Your games", |r| {
                matches!(r, GameRelationship::Participant | GameRelationship::Creator)
            })}
            {section("Invited by name", |r| r == GameRelationship::Invited)}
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
fn GameEntry(
    client: Client,
    game: GameRow,
    has_unread: bool,
    drafting: Signal<bool>,
    chat_draft: Signal<String>,
) -> Element {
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
    let ready = start_waits_for(&seats).is_none();
    // A spent seat is nobody's, so it is not one of the sides.
    let sides: Vec<&str> = seats
        .iter()
        .filter(|seat| seat.standing != Standing::Spent)
        .map(|seat| seat.name.as_str())
        .collect();
    let sides = if sides.is_empty() {
        "No seats yet".to_string()
    } else {
        sides.join(" vs ")
    };
    let to_select = game.id.clone();
    // The open game's invitations are answered on its own seats, so there is
    // one Accept for each seat on the page.
    let invitation = only_invitation(&seats, viewer.as_ref())
        .filter(|_| !is_selected && status == GameStatus::Waiting);
    let mut drafting = drafting;

    rsx! {
        div { class: "game-row-wrapper",
            button {
                class: if is_selected { "game-row game-row-active" } else { "game-row" },
                onclick: move |_| {
                    drafting.set(false);
                    client.select(to_select.clone());
                },
                div { class: "game-row-top",
                    span { class: "game-status-badge game-status-{status_slug(status, ready)}",
                        "{status_label(status, ready)}"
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
                OpenGame { client, game: game.clone(), screen, chat_draft }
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
                        "Reject"
                    }
                }
            }
        }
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

fn seat_draft_label(kind: AdditionalSeatKind) -> &'static str {
    match kind {
        AdditionalSeatKind::Named => "Invite by name",
        AdditionalSeatKind::Open => "Open seat (any player may claim)",
        AdditionalSeatKind::Email => "Invite by email",
        AdditionalSeatKind::Engine => "Bot (Greedy)",
    }
}

fn seat_draft_kind_label(kind: AdditionalSeatKind) -> &'static str {
    match kind {
        AdditionalSeatKind::Engine => "Bot",
        AdditionalSeatKind::Named | AdditionalSeatKind::Open | AdditionalSeatKind::Email => "Human",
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

fn status_label(status: GameStatus, ready_to_start: bool) -> &'static str {
    match status {
        GameStatus::Waiting if ready_to_start => "Ready to start",
        GameStatus::Waiting => "Waiting",
        GameStatus::Active => "Playing",
        GameStatus::Finished => "Finished",
        GameStatus::Aborted => "Aborted",
    }
}

fn status_slug(status: GameStatus, ready_to_start: bool) -> &'static str {
    match status {
        GameStatus::Waiting if ready_to_start => "ready",
        GameStatus::Waiting => "waiting",
        GameStatus::Active => "active",
        GameStatus::Finished => "finished",
        GameStatus::Aborted => "aborted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vs_engine_seats_are_one_human_one_engine() {
        let (include_creator, additional) = preset_draft(NewGameKind::VsEngine);
        let seats = build_seats(include_creator, 0, &additional, Some("Alice"));
        assert_eq!(seats.len(), 2);
        assert_eq!(seats[0].kind, SeatKind::Human);
        assert_eq!(seats[0].display_name, "Alice");
        assert_eq!(seats[1].kind, SeatKind::Engine);
        assert!(seats[1].engine_id.is_some());
    }

    #[test]
    fn vs_friend_seat_is_a_named_invitation_waiting_for_a_name() {
        let (include_creator, additional) = preset_draft(NewGameKind::VsFriend);
        assert!(include_creator);
        assert_eq!(additional.len(), 1);
        assert_eq!(additional[0].kind, AdditionalSeatKind::Named);
        assert!(additional[0].name.is_empty());
    }

    #[test]
    fn vs_human_seats_are_both_human() {
        let (include_creator, additional) = preset_draft(NewGameKind::VsHuman);
        let seats = build_seats(include_creator, 0, &additional, Some("Alice"));
        assert_eq!(seats.len(), 2);
        assert!(seats.iter().all(|seat| seat.kind == SeatKind::Human));
        assert_eq!(seats[0].display_name, "Alice");
    }

    #[test]
    fn engine_vs_engine_has_no_creator_seat_and_ignores_display_name() {
        let (include_creator, additional) = preset_draft(NewGameKind::EngineVsEngine);
        assert!(!include_creator);
        let seats = build_seats(include_creator, 0, &additional, Some("Alice"));
        assert_eq!(seats.len(), 2);
        assert!(seats.iter().all(|seat| seat.kind == SeatKind::Engine));
        assert!(seats.iter().all(|seat| seat.engine_id.is_some()));
        assert!(seats.iter().all(|seat| seat.display_name != "Alice"));
    }

    #[test]
    fn anonymous_creator_gets_a_generic_name_instead_of_a_hardcoded_one() {
        let (include_creator, additional) = preset_draft(NewGameKind::VsEngine);
        let seats = build_seats(include_creator, 0, &additional, None);
        assert_ne!(seats[0].display_name, "Alice");
        assert!(!seats[0].display_name.is_empty());
    }

    #[test]
    fn removing_the_creator_row_seats_only_the_others() {
        let seats = build_seats(
            false,
            0,
            &[AdditionalSeatDraft {
                kind: AdditionalSeatKind::Engine,
                name: String::new(),
            }],
            Some("Alice"),
        );
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0].kind, SeatKind::Engine);
    }

    fn engine_seat() -> AdditionalSeatDraft {
        AdditionalSeatDraft {
            kind: AdditionalSeatKind::Engine,
            name: String::new(),
        }
    }

    #[test]
    fn draft_rows_puts_you_at_position_zero_by_default() {
        let rows = draft_rows(true, 0, &[engine_seat()]);
        assert_eq!(rows, vec![DraftRow::You, DraftRow::Seat(0, engine_seat())]);
    }

    #[test]
    fn draft_rows_can_place_you_after_other_seats() {
        let rows = draft_rows(true, 1, &[engine_seat()]);
        assert_eq!(rows, vec![DraftRow::Seat(0, engine_seat()), DraftRow::You]);
    }

    #[test]
    fn draft_rows_omits_you_when_not_included() {
        let rows = draft_rows(false, 0, &[engine_seat(), engine_seat()]);
        assert_eq!(
            rows,
            vec![
                DraftRow::Seat(0, engine_seat()),
                DraftRow::Seat(1, engine_seat())
            ]
        );
    }

    #[test]
    fn swap_draft_rows_moves_you_down_past_a_seat() {
        // Bot-Showdown-style "vs Engine": you're first, one engine second —
        // this is exactly the scenario that motivated adding reordering to
        // the draft itself, since a one-click preset never passes through a
        // `Waiting` screen where the post-creation reorder endpoint would
        // otherwise be reachable.
        let (new_position, new_seats) = swap_draft_rows(true, 0, &[engine_seat()], 0, 1);
        assert_eq!(new_position, 1);
        assert_eq!(new_seats, vec![engine_seat()]);
        // The engine seat itself is unchanged, just now first.
        assert_eq!(
            draft_rows(true, new_position, &new_seats),
            vec![DraftRow::Seat(0, engine_seat()), DraftRow::You]
        );
    }

    #[test]
    fn swap_draft_rows_reorders_two_additional_seats_leaving_you_in_place() {
        let named = AdditionalSeatDraft {
            kind: AdditionalSeatKind::Named,
            name: "Bob".to_string(),
        };
        // you, engine, named -- swap the two additional seats (positions 1, 2).
        let (new_position, new_seats) =
            swap_draft_rows(true, 0, &[engine_seat(), named.clone()], 1, 2);
        assert_eq!(
            new_position, 0,
            "you weren't involved in the swap, so your position is unchanged"
        );
        assert_eq!(new_seats, vec![named, engine_seat()]);
    }

    #[test]
    fn swap_draft_rows_out_of_range_is_a_no_op() {
        let (new_position, new_seats) = swap_draft_rows(true, 0, &[engine_seat()], 0, 5);
        assert_eq!(new_position, 0);
        assert_eq!(new_seats, vec![engine_seat()]);
    }

    #[test]
    fn build_seats_honors_a_non_zero_creator_position() {
        let seats = build_seats(true, 1, &[engine_seat()], Some("Alice"));
        assert_eq!(seats.len(), 2);
        assert_eq!(seats[0].kind, SeatKind::Engine);
        assert_eq!(seats[1].kind, SeatKind::Human);
        assert_eq!(seats[1].display_name, "Alice");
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
