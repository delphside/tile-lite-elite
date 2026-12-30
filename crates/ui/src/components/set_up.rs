//! What a game's creator is shown until it starts (71-07, *Setting up a
//! game*): the rows that add a seat, its terms, and its buttons. A new game that
//! only the page knows of and one that exists are set up with the same ones.

use dioxus::prelude::*;
use game_wire::{GameMessage, GameView};

use crate::app::IS_ONLINE;
use crate::client::{Client, SetUp};
use crate::components::name_input::NameAutocompleteInput;
use crate::edition_label::edition_label;
use crate::new_game::{AddedSeat, Asked, hours_allowed, hours_typed};
use crate::terms::Term;
use crate::time_format::time_limit_label;

// ----- adding a seat ----------------------------------------------------------

const CAPTION: &str = "Add new seat";

/// A row for each way to add a seat to a game that has not started. An invited
/// seat's invitation is sent with it.
#[component]
pub fn AddSeats(
    client: Client,
    of: SetUp,
    /// Whether the rest of what a seat needs is there.
    is_ready: bool,
    on_add: EventHandler<AddedSeat>,
) -> Element {
    rsx! {
        div { class: "add-seats", role: "group", aria_label: "{CAPTION}",
            p { class: "add-seats-caption", "{CAPTION}" }
            for row in AddedSeat::ALL {
                AddSeat {
                    key: "{row:?}",
                    client,
                    of: of.clone(),
                    row,
                    is_ready,
                    on_add,
                }
            }
        }
    }
}

struct Words {
    /// What the row is called to somebody who cannot see where it is.
    label: &'static str,
    /// Who the seat is for, at the row's start.
    who: &'static str,
    button: &'static str,
}

fn words(row: AddedSeat) -> Words {
    let (label, who, button) = match row {
        AddedSeat::Named => ("Invite a player", "Player", "Invite"),
        AddedSeat::Email => ("Invite by email", "Email", "Invite"),
        AddedSeat::Open => ("Let anyone join", "Anyone", "Open seat"),
        AddedSeat::Bot => ("Add a bot", "Bot", "Add"),
        AddedSeat::Own => ("Add yourself", "Yourself", "Add"),
    };
    Words { label, who, button }
}

#[component]
fn AddSeat(
    client: Client,
    of: SetUp,
    row: AddedSeat,
    is_ready: bool,
    on_add: EventHandler<AddedSeat>,
) -> Element {
    let rows = client.add_rows(&of);
    let can_submit = is_ready && !client.is_loading() && client.seat_asked_for(&of, row).is_some();
    let typed = rows.typed(row).to_string();
    let Words { label, who, button } = words(row);
    let set_typed = use_callback(move |typed: String| {
        client.change_add_rows(&of, |rows| rows.set_typed(row, typed));
    });
    // A real `<form>` rather than per-input `onkeydown`, so Enter works from any
    // control, and for the reason `auth_panel` documents: a browser autofill
    // selection dispatches a keydown-shaped event with `.key` undefined, and
    // Dioxus marshalling that missing key threw mid-render and wedged the
    // runtime. An email input is exactly what a browser offers to autofill, so a
    // keydown handler here would be inviting that back.
    rsx! {
        form {
            class: "add-seat",
            aria_label: "{label}",
            // Stops the native submit's page reload: dioxus 0.7 prevents
            // the default only when the handler asks. See auth_panel.
            onsubmit: move |event: FormEvent| {
                event.prevent_default();
                if can_submit {
                    on_add.call(row);
                }
            },
            span { class: "add-seat-who", "{who}" }
            match row {
                AddedSeat::Named => rsx! {
                    NameAutocompleteInput {
                        value: typed,
                        on_change: move |value| set_typed.call(value),
                        server_url: (client.server_url)(),
                        token: client.token(),
                        placeholder: "Name".to_string(),
                    }
                },
                AddedSeat::Email => rsx! {
                    input {
                        class: "seat-draft-name-input",
                        r#type: "email",
                        placeholder: "Address",
                        value: "{typed}",
                        oninput: move |event| set_typed.call(event.value()),
                    }
                },
                AddedSeat::Bot => rsx! {
                    select {
                        class: "seat-draft-name-input",
                        aria_label: "Bot",
                        onchange: move |event| set_typed.call(event.value()),
                        for (engine, name) in (client.bots)() {
                            option { key: "{engine}", value: "{engine}", selected: typed == engine, "{name}" }
                        }
                    }
                },
                AddedSeat::Open | AddedSeat::Own => rsx! {},
            }
            button {
                class: "toggle-button toggle-button-muted",
                disabled: !can_submit,
                r#type: "submit",
                "{button}"
            }
            Problem { said: rows.problem(Asked::Seat(row)).map(str::to_string) }
        }
    }
}

/// Why something asked for here was not done.
#[component]
fn Problem(said: Option<String>) -> Element {
    rsx! {
        if let Some(said) = said {
            p { class: "add-seat-problem", role: "alert", "{said}" }
        }
    }
}

// ----- the terms --------------------------------------------------------------

/// A control for each term, with what it shows, whether that is still to be
/// sent and why the last change was not made.
#[component]
pub fn Terms(
    edition: String,
    hours: String,
    is_disabled: bool,
    on_choose: EventHandler<(Term, String)>,
    /// What stands beside each control.
    #[props(default = VNode::empty())]
    beside_edition: Element,
    #[props(default = VNode::empty())] beside_hours: Element,
) -> Element {
    let (least, most) = hours_allowed();
    rsx! {
        div { class: "game-builder-term",
            // Around its control and not by an id, as a new game and a saved one
            // may both be on the page.
            label {
                "Edition: "
                select {
                    disabled: is_disabled,
                    value: "{edition}",
                    onchange: move |event| on_choose.call((Term::Edition, event.value())),
                    // A list drawn afresh is given its value before it has options, so
                    // the one chosen says so itself.
                    for name in rules_shared::VariantRules::EDITION_NAMES {
                        option { value: "{name}", selected: edition == *name, "{edition_label(name)}" }
                    }
                }
            }
            {beside_edition}
        }
        div { class: "game-builder-term",
            label {
                "Time per move (hours): "
                input {
                    r#type: "number",
                    disabled: is_disabled,
                    min: "{least}",
                    max: "{most}",
                    class: "seat-draft-name-input",
                    value: "{hours}",
                    oninput: move |event| on_choose.call((Term::TimeLimit, event.value())),
                }
            }
            {beside_hours}
            if hours_typed(&hours).is_none() {
                div { class: "seat-draft-hint", "Between {least} and {most} hours ({most / 24} days)." }
            }
        }
    }
}

/// The terms of a game that exists and has not started: its creator's to
/// change, and there for everybody else to read.
#[component]
pub fn GameTerms(client: Client, view: GameView, is_creator: bool) -> Element {
    if !is_creator {
        return rsx! {
            p { class: "game-builder-terms", "Edition: {edition_label(view.variant.name())}" }
            p { class: "game-builder-terms",
                "Time per move: {time_limit_label(view.move_time_limit_seconds)}"
            }
        };
    }
    let terms = client.terms();
    rsx! {
        Terms {
            edition: terms.shown(Term::Edition, &view),
            hours: terms.shown(Term::TimeLimit, &view),
            is_disabled: client.is_loading(),
            on_choose: move |(term, chosen)| client.choose_term(term, chosen),
            beside_edition: rsx! {
                ChangeTerm { client, view: view.clone(), term: Term::Edition }
            },
            beside_hours: rsx! {
                ChangeTerm { client, view, term: Term::TimeLimit }
            },
        }
    }
}

/// Sends a term once its control shows other than the game's own, as everybody
/// invited is told of the change.
#[component]
fn ChangeTerm(client: Client, view: GameView, term: Term) -> Element {
    let terms = client.terms();
    rsx! {
        if terms.is_unsent(term, &view) {
            button {
                class: "toggle-button",
                disabled: client.is_loading() || !IS_ONLINE() || terms.message(term, &view).is_none(),
                onclick: move |_| client.change_term(term),
                "Change"
            }
        }
        Problem { said: terms.of(term).problem.clone() }
    }
}

// ----- the buttons ------------------------------------------------------------

/// The buttons of a game that has not started, for its creator, and what the
/// start still waits for.
#[component]
pub fn StartRow(
    client: Client,
    of: SetUp,
    waits_for: Option<String>,
    /// While what was asked for may change which game this is.
    is_fixed: bool,
    on_start: EventHandler<()>,
    on_remove: EventHandler<()>,
) -> Element {
    let is_busy = client.is_loading() || is_fixed;
    let is_saved = matches!(of, SetUp::Game(_));
    let mut is_asking = use_signal(|| false);
    let problem = client
        .add_rows(&of)
        .problem(Asked::Start)
        .map(str::to_string);
    rsx! {
        div { class: "game-builder-add-row",
            button {
                class: "toggle-button",
                disabled: is_busy || !IS_ONLINE() || waits_for.is_some(),
                onclick: move |_| on_start.call(()),
                "Start Game"
            }
            button {
                class: "toggle-button toggle-button-muted",
                disabled: is_busy,
                onclick: move |_| {
                    // Nobody has been told of a game that only the page knows.
                    if is_saved {
                        is_asking.set(true);
                    } else {
                        on_remove.call(());
                    }
                },
                "Remove Game"
            }
            if let Some(waits_for) = &waits_for {
                span { class: "games-panel-hint", "{waits_for}" }
            }
            Problem { said: problem }
        }
        if is_asking() {
            Question {
                title: "Remove this game?",
                copy: "It will be called off for everyone invited, and this can't be undone.",
                yes: "Remove Game",
                on_answer: move |is_yes| {
                    is_asking.set(false);
                    if is_yes {
                        on_remove.call(());
                    }
                },
            }
        }
    }
}

/// Ends a game in play for everybody, once its creator has said they are sure.
#[component]
pub fn AbortGame(client: Client) -> Element {
    let mut is_asking = use_signal(|| false);
    rsx! {
        div { class: "game-builder-add-row",
            button {
                class: "toggle-button toggle-button-muted",
                disabled: client.is_loading(),
                onclick: move |_| is_asking.set(true),
                "Abort Game"
            }
        }
        if is_asking() {
            Question {
                title: "Abort this game?",
                copy: "This ends the game for everyone right away and can't be undone. It won't affect anyone's rating.",
                yes: "Abort Game",
                on_answer: move |is_yes| {
                    is_asking.set(false);
                    if is_yes {
                        client.send(GameMessage::Abort);
                    }
                },
            }
        }
    }
}

/// Asks before something that cannot be taken back.
#[component]
pub fn Question(
    title: String,
    copy: String,
    yes: String,
    on_answer: EventHandler<bool>,
) -> Element {
    rsx! {
        div { class: "modal-backdrop",
            div { class: "modal-card", role: "dialog",
                h2 { class: "modal-title", "{title}" }
                p { class: "modal-copy", "{copy}" }
                div { class: "modal-actions",
                    button {
                        class: "toggle-button toggle-button-muted",
                        onclick: move |_| on_answer.call(false),
                        "Cancel"
                    }
                    button {
                        class: "toggle-button",
                        onclick: move |_| on_answer.call(true),
                        "{yes}"
                    }
                }
            }
        }
    }
}
