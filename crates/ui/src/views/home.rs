use std::rc::Rc;

use api::RatingPointDto;
use dioxus::prelude::*;
use game_wire::{GameId, GameMessage, GameStatus, GameView, MoveRecord};
use rules_shared::{Direction, Tile};

use crate::app::{IS_ONLINE, fetch_player_rating_history};
use crate::client::Client;
use crate::components::board_view::BoardView;
use crate::components::rack_view::{OtherRack, RackView, leave_to_button};
use crate::edition_label::edition_label;
use crate::seats::{SeatRow, aborted_label, describe, seats_of, short_names};
use crate::state::{CompositionKey, Screen, winners};
use crate::time_format::format_time_remaining;

/// The open game: the board, and below it the player's rack and what they can
/// do with it.
#[component]
pub fn Home(
    client: Client,
    /// Take me to the unread messages, switching game if they are elsewhere.
    on_show_unread: EventHandler<()>,
) -> Element {
    let screen = client.screen();
    let has_rack = screen
        .as_ref()
        .is_some_and(|screen| screen.rack().is_some());

    // Keyboard typing (letter placement, backspace) only works while this
    // element has DOM focus. Clicking a board cell reclaims focus here
    // explicitly, since a plain, non-form element losing focus to e.g. a
    // turn-action button is otherwise a dead end — nothing else would
    // naturally hand focus back.
    let mut keyboard_focus: Signal<Option<Rc<MountedData>>> = use_signal(|| None);
    // Resigning cannot be undone, so it asks first, about the seat it was asked
    // for: the one being acted for may change while the question stands.
    let confirming_resign = use_signal(|| None::<CompositionKey>);

    rsx! {
        section {
            class: "workspace-main",
            tabindex: "0",
            onmounted: move |event| keyboard_focus.set(Some(event.data())),
            onkeydown: move |event| on_key(client, confirming_resign, &event),
            StatusStrip { client, screen: screen.clone() }
            if !has_rack {
                if let Some(error) = (client.error_message)() {
                    p { class: "error-banner", "{error}" }
                } else if let Some(info) = (client.info_message)() {
                    p { class: "status-banner", "{info}" }
                }
            }
            div { class: "board-panel",
                BoardView {
                    client,
                    screen: screen.clone(),
                    on_click: move |_| {
                        if let Some(handle) = keyboard_focus() {
                            spawn(async move {
                                let _ = handle.set_focus(true).await;
                            });
                        }
                    },
                }
            }
            if let Some(screen) = screen.filter(|_| has_rack) {
                RackPanel { client, screen, confirming_resign, on_show_unread }
            }
        }
    }
}

/// Which game this is, and how it stands or ended.
#[component]
fn StatusStrip(client: Client, screen: Option<Screen>) -> Element {
    let is_loading = client.is_loading();
    let working = rsx! {
        if is_loading {
            span { class: "meta-chip", "Working..." }
        }
    };
    let Some(screen) = screen else {
        return rsx! { div { class: "status-strip", {working} } };
    };
    let view = &screen.view;
    let seats = seats_of(view);
    let names = short_names(&seats);
    let status = screen.status();
    let on_turn = name_of(&names, screen.drawn.seat_on_turn);
    rsx! {
        div { class: "status-strip",
            span { class: "meta-chip", "{edition_label(view.variant.name())}" }
            span { class: "meta-chip", "{status_text(status, &seats)}" }
            if status == GameStatus::Active {
                span { class: "meta-chip", "Turn: {on_turn}" }
                if !screen.drawn.behind {
                    span { class: "meta-chip",
                        "{format_time_remaining(view.turn_started_at, view.move_time_limit_seconds)}"
                    }
                }
            }
            {working}
        }
        if screen.drawn.result_is_due(view) {
            p { class: "game-over-banner",
                "{result(view, &names)}"
                RatingChange { client, game: view.game_id.clone() }
            }
        }
    }
}

/// What a finished game did to the player's rating, from their history: the
/// server settles it as it saves the end. Nothing where the game changed no
/// rating of theirs, or their history cannot be read.
#[component]
fn RatingChange(client: Client, game: GameId) -> Element {
    let wanted = game.clone();
    let found = use_resource(use_reactive!(|(wanted,)| async move {
        let token = client.token();
        let player = client.viewer()?;
        let url = client.server_url.peek().clone();
        let points = fetch_player_rating_history(&url, &player.0, token.as_deref())
            .await
            .ok()?;
        let change = rating_change(&points, &wanted)?;
        Some((wanted, change))
    }));
    // The change for the game open before is not this one's.
    let Some(Some((_, (before, after)))) =
        found().filter(|found| found.as_ref().is_some_and(|(of, _)| *of == game))
    else {
        return rsx! {};
    };
    let class = if after >= before {
        "rating-delta rating-delta-up"
    } else {
        "rating-delta rating-delta-down"
    };
    rsx! {
        span { class, "Your rating: {before:.0} → {after:.0} ({after - before:+.0})" }
    }
}

/// A player's rating before and after a game, or `None` where it changed
/// nothing or came from a server that does not say what it was before.
fn rating_change(points: &[RatingPointDto], game: &GameId) -> Option<(f64, f64)> {
    let point = points
        .iter()
        .find(|point| point.game_id.as_ref() == Some(&game.0))?;
    Some((point.rating_before?, point.rating_after))
}

/// The scores, the message for the player, their racks and their actions.
#[component]
fn RackPanel(
    client: Client,
    screen: Screen,
    confirming_resign: Signal<Option<CompositionKey>>,
    on_show_unread: EventHandler<()>,
) -> Element {
    let mut confirming_resign = confirming_resign;
    let Some(key) = screen.key.clone() else {
        return rsx! {};
    };
    let view = &screen.view;
    let rules = view.variant.rules();
    let rows = seats_of(view);
    let names = short_names(&rows);
    let own = screen.own_seats();
    let is_active = screen.status() == GameStatus::Active;
    let is_busy = client.is_loading();
    let composition = &screen.composition;
    let moves = screen.drawn.moves(view);

    let scores = rows.iter().zip(seat_labels(&names)).map(|(row, label)| {
        let is_on_turn = row.number == screen.drawn.seat_on_turn;
        let score = screen.drawn.score(view, row.number).unwrap_or(0);
        rsx! {
            span {
                key: "{row.number}",
                class: if is_on_turn { "rack-score rack-score-active" } else { "rack-score" },
                span { class: "rack-score-name", "{label}" }
                span { class: "rack-score-value", "{score}" }
                if let Some(delta) = last_move_delta(moves, row.number) {
                    span { class: "rack-score-delta", "{delta:+}" }
                }
            }
        }
    });

    let has_undecided_blank = composition
        .staged
        .iter()
        .any(|staged| staged.tile == Tile::Blank { acting_as: None });
    let blank_letters = rules.letters().map(|letter| {
        let grapheme = rules.letter_grapheme(letter).to_string();
        rsx! {
            button {
                key: "{grapheme}",
                class: "blank-letter-button",
                onclick: move |_| client.compose(|move_, _, _| move_.name_blank(letter)),
                "{grapheme}"
            }
        }
    });

    // The one message slot, of one size whatever is in it, so that it never
    // moves the tiles below. What went wrong comes first: it is about the
    // arrangement on the board, and goes as soon as that is changed. Then the
    // arrangement, then whose turn it is.
    let preview = client
        .dictionaries
        .read()
        .get(&view.language)
        .and_then(|dictionary| {
            composition.preview(&screen.drawn.board, screen.rack()?, &rules, dictionary)
        });
    let message = if let Some(error) = (client.error_message)() {
        rsx! {
            div { class: "preview-banner preview-banner-error",
                p { class: "composer-copy", "{error}" }
            }
        }
    } else if let Some(preview) = preview {
        rsx! {
            div { class: if preview.is_legal { "preview-banner" } else { "preview-banner preview-banner-error" },
                div { class: "preview-banner-top",
                    h3 { class: "preview-title", "{preview.headline}" }
                    if let Some(score) = preview.score {
                        span { class: "preview-score", "+{score}" }
                    }
                }
                if preview.is_legal && !preview.detail.is_empty() {
                    p { class: "composer-copy", "{preview.detail}" }
                }
            }
        }
    } else if is_active {
        rsx! {
            div { class: "preview-banner",
                p { class: "composer-copy", "{turn_message(&screen, &names)}" }
            }
        }
    } else {
        rsx! {}
    };

    let is_exchanging = composition.is_exchanging();
    let chosen = composition.exchange.as_ref().map_or(0, |tiles| tiles.len());
    let can_act = IS_ONLINE() && !is_busy && screen.is_on_turn();
    let can_play = can_play(client, &screen);
    let can_resign = IS_ONLINE() && !is_busy && screen.can_compose();
    let can_turn = composition.staged.len() == 1;
    let turn_label = match composition.direction(&screen.drawn.board) {
        Direction::Horizontal => "⇄ Switch to Down",
        Direction::Vertical => "⇄ Switch to Across",
    };
    let seat = key.seat;
    let own_name = name_of(&names, seat);
    let (pass_key, exchange_key, resign_key) = (key.clone(), key.clone(), key.clone());
    let asked = resigning(confirming_resign, &screen);
    let exchange_tiles: Vec<Tile> = composition
        .exchange
        .iter()
        .flatten()
        .map(|(_, tile)| *tile)
        .collect();

    rsx! {
        div { class: "rack-panel",
            // The scores and the bag, where the eye already is: on a phone the
            // table of seats is far above the board (#3).
            div { class: "rack-scores",
                if view.status != GameStatus::Waiting { {scores} }
                // Unread chat, where the eye already is. On a
                // phone the chat panel can be off screen
                // entirely, and an indicator only in the games
                // list tells nobody anything while they are
                // playing. Same signal as the chat panel's own,
                // so the two cannot disagree.
                if crate::app::HAS_UNREAD_CHAT() {
                    // A button, not a label: it says there is a
                    // message somewhere below, so it should be
                    // the way to get there. Scrolling the panel
                    // into view is also what marks the message
                    // read, since the seen clock only counts
                    // time the chat is actually visible.
                    button {
                        // Colour says *where*: gold for this
                        // game, clay for another — the same
                        // colours the game rows use, so the two
                        // read as one signal rather than two.
                        class: if crate::app::UNREAD_IS_THIS_GAME() {
                            "rack-scores-unread rack-scores-unread-here"
                        } else {
                            "rack-scores-unread rack-scores-unread-elsewhere"
                        },
                        title: if crate::app::UNREAD_IS_THIS_GAME() {
                            "New message in this game — click to read it"
                        } else {
                            "New message in another game"
                        },
                        onkeydown: move |event| leave_to_button(&event),
                        onclick: move |_| on_show_unread.call(()),
                        "✉"
                    }
                }
                span { class: "rack-scores-bag", "Bag {view.bag_count}" }
            }
            if has_undecided_blank {
                div { class: "blank-picker",
                    p { class: "composer-copy", "Blank tile — choose a letter" }
                    div {
                        class: "blank-picker-grid",
                        onkeydown: move |event| leave_to_button(&event),
                        {blank_letters}
                    }
                }
            }
            div { class: "preview-slot", {message} }
            if own.len() > 1 {
                p { class: "rack-owner", "{own_name}" }
            }
            div { class: "rack-row",
                RackView { client, screen: screen.clone() }
            }
            for other in own.iter().copied().filter(|other| *other != seat) {
                OtherRack {
                    key: "{other}",
                    client,
                    screen: screen.clone(),
                    seat: other,
                    name: name_of(&names, other),
                }
            }

            div { class: "turn-actions",
                div { class: "turn-actions-left",
                    if screen.rack().is_some_and(|rack| !rack.is_empty()) {
                        button {
                            class: "direction-button direction-button-muted",
                            onclick: move |_| client.shuffle_rack(),
                            "Shuffle"
                        }
                    }
                    if !composition.staged.is_empty() {
                        button {
                            class: "direction-button direction-button-muted",
                            onkeydown: move |event| leave_to_button(&event),
                            onclick: move |_| client.compose(|move_, _, _| move_.clear()),
                            "Clear"
                        }
                    }
                    if can_turn {
                        button {
                            class: "direction-button direction-button-muted",
                            title: "Change which way this word reads — same as pressing space bar",
                            onclick: move |_| client.compose(|move_, board, _| move_.turn(board)),
                            "{turn_label}"
                        }
                    }
                }
                div {
                    class: "turn-actions-buttons",
                    onkeydown: move |event| leave_to_button(&event),
                    if is_active && is_exchanging {
                        button {
                            class: "toggle-button toggle-button-muted",
                            disabled: is_busy,
                            onclick: move |_| client.compose(|move_, _, _| move_.clear()),
                            "Cancel"
                        }
                        button {
                            class: "toggle-button",
                            disabled: !can_act || chosen == 0,
                            onclick: move |_| {
                                client
                                    .take_turn(
                                        exchange_key.clone(),
                                        GameMessage::Exchange {
                                            seat,
                                            tiles: exchange_tiles.clone(),
                                        },
                                    )
                            },
                            "Confirm Exchange ({chosen})"
                        }
                    }
                    if is_active && !is_exchanging {
                        button {
                            class: "toggle-button toggle-button-muted",
                            disabled: !can_act,
                            onclick: move |_| {
                                client.take_turn(pass_key.clone(), GameMessage::Pass { seat })
                            },
                            "Pass"
                        }
                        button {
                            class: "toggle-button toggle-button-muted",
                            disabled: !can_act,
                            onclick: move |_| client.compose(|move_, _, _| move_.start_exchange()),
                            "Exchange"
                        }
                        button {
                            class: "toggle-button",
                            disabled: !can_play,
                            onclick: move |_| play(client),
                            "Play"
                        }
                    }
                }
                if is_active && !is_exchanging {
                    div {
                        class: "turn-actions-resign",
                        onkeydown: move |event| leave_to_button(&event),
                        button {
                            class: "toggle-button toggle-button-muted resign-button",
                            disabled: !can_resign,
                            onclick: move |_| confirming_resign.set(Some(resign_key.clone())),
                            "Resign"
                        }
                    }
                }
            }
        }

        if let Some(resigning) = asked {
            div { class: "modal-backdrop",
                div { class: "modal-card",
                    h2 { class: "modal-title", "Resign this game?" }
                    p { class: "modal-copy",
                        if own.len() > 1 {
                            "{name_of(&names, resigning.seat)} leaves the game — there's no undoing it."
                        } else {
                            "You leave the game — there's no undoing it."
                        }
                    }
                    div { class: "modal-actions",
                        button {
                            class: "toggle-button toggle-button-muted",
                            onmounted: move |event| async move {
                                let _ = event.set_focus(true).await;
                            },
                            onclick: move |_| confirming_resign.set(None),
                            "Cancel"
                        }
                        button {
                            class: "toggle-button",
                            onclick: move |_| {
                                confirming_resign.set(None);
                                let seat = resigning.seat;
                                client.take_turn(resigning.clone(), GameMessage::Resign { seat });
                            },
                            "Yes, resign"
                        }
                    }
                }
            }
        }
    }
}

/// Whether the staged tiles may be sent. Whether they make a legal word is the
/// server's to say, so an arrangement marked illegal may be sent too.
fn can_play(client: Client, screen: &Screen) -> bool {
    IS_ONLINE()
        && !client.is_loading()
        && screen.is_on_turn()
        && !screen.composition.is_exchanging()
        && !screen.composition.staged.is_empty()
}

fn play(client: Client) {
    let Some(screen) = client.screen() else {
        return;
    };
    let Some(key) = screen.key.clone().filter(|_| can_play(client, &screen)) else {
        return;
    };
    match screen.composition.candidate(&screen.drawn.board) {
        Ok(candidate) => client.take_turn(
            key.clone(),
            GameMessage::Place {
                seat: key.seat,
                candidate,
            },
        ),
        Err(error) => {
            let mut error_message = client.error_message;
            error_message.set(Some(error));
        }
    }
}

/// The seat whose resigning is being asked about, while the open game is in
/// play and the player still has it there.
fn resigning(
    confirming_resign: Signal<Option<CompositionKey>>,
    screen: &Screen,
) -> Option<CompositionKey> {
    confirming_resign().filter(|asked| {
        screen.view.status == GameStatus::Active
            && asked.game == screen.view.game_id
            && screen.own_seats().contains(&asked.seat)
    })
}

fn on_key(
    client: Client,
    confirming_resign: Signal<Option<CompositionKey>>,
    event: &KeyboardEvent,
) {
    let Some(screen) = client.screen() else {
        return;
    };
    // The word waits behind the question, wherever in it the player clicks.
    if resigning(confirming_resign, &screen).is_some() {
        return;
    }
    // Wherever the cursor is: once tiles are staged, Enter plays them as the
    // Play button does.
    if event.key() == Key::Enter {
        if can_play(client, &screen) {
            event.prevent_default();
            play(client);
        }
        return;
    }
    if screen.composition.cursor.is_none() || !screen.can_compose() {
        return;
    }
    // Holding any of Ctrl/Shift/Alt while arrowing lets the cursor step *onto*
    // occupied cells (a played letter, or a tile staged earlier this turn)
    // instead of skipping past them — e.g. to land on a specific staged tile
    // and Delete it.
    let onto_occupied = event
        .modifiers()
        .intersects(Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::ALT);
    let step = |direction, forward| {
        event.prevent_default();
        client
            .compose(|move_, board, _| move_.move_cursor(board, direction, forward, onto_occupied));
    };
    match event.key() {
        Key::ArrowLeft => step(Direction::Horizontal, false),
        Key::ArrowRight => step(Direction::Horizontal, true),
        Key::ArrowUp => step(Direction::Vertical, false),
        Key::ArrowDown => step(Direction::Vertical, true),
        Key::Backspace => {
            event.prevent_default();
            client.compose(|move_, board, _| move_.backspace(board));
        }
        Key::Delete => {
            event.prevent_default();
            client.compose(|move_, _, _| move_.delete());
        }
        Key::Character(text) if text == " " => {
            if screen.composition.staged.len() == 1 {
                event.prevent_default();
                client.compose(|move_, board, _| move_.turn(board));
            }
        }
        Key::Character(text) if text.chars().count() == 1 && screen.can_stage() => {
            let alphabet = screen.view.variant.rules().alphabet;
            if let Some(letter) = alphabet.to_letter(&text.to_uppercase()) {
                event.prevent_default();
                client.compose(|move_, board, rack| move_.type_letter(board, rack, letter));
            }
        }
        _ => {}
    }
}

// ----- the words --------------------------------------------------------------

fn name_of(names: &[String], seat: u8) -> String {
    names
        .get(usize::from(seat))
        .cloned()
        .unwrap_or_else(|| "Unknown".to_string())
}

/// What just happened and whose turn it is now, as drawn.
fn turn_message(screen: &Screen, names: &[String]) -> String {
    let seat = screen.drawn.seat_on_turn;
    let own = screen.own_seats();
    let turn = if !own.contains(&seat) || screen.drawn.behind {
        format!("Waiting for {}", name_of(names, seat))
    } else if own.len() > 1 {
        format!("Your turn, as {}", name_of(names, seat))
    } else {
        "Your turn".to_string()
    };
    match screen.drawn.last_turn(&screen.view) {
        Some(last) => format!("{}. {turn}", describe(last, &name_of(names, last.seat))),
        None => turn,
    }
}

fn status_text(status: GameStatus, seats: &[SeatRow]) -> &'static str {
    match status {
        GameStatus::Waiting => "Waiting",
        GameStatus::Active => "Playing",
        GameStatus::Finished => "Finished",
        GameStatus::Aborted => aborted_label(seats),
    }
}

/// How the game ended. An aborted game has no result, only how it ended.
fn result(view: &GameView, names: &[String]) -> String {
    if view.status == GameStatus::Aborted {
        return format!("Game {}.", aborted_label(&seats_of(view)).to_lowercase());
    }
    let won: Vec<String> = winners(view)
        .into_iter()
        .map(|seat| name_of(names, seat))
        .collect();
    let outcome = match won.as_slice() {
        [] => "Game over.".to_string(),
        [winner] => format!("Game over — {winner} won!"),
        [first @ .., last] => {
            format!(
                "Game over — it's a tie between {} and {last}!",
                first.join(", ")
            )
        }
    };
    match view.final_bonus {
        Some(bonus) if bonus.points > 0 => format!(
            "{outcome} {} went out and picked up a {}-point bonus from the other players' racks.",
            name_of(names, bonus.seat),
            bonus.points
        ),
        _ => outcome,
    }
}

/// Short labels for the seats, unique within this game.
///
/// The scores row has to fit several seats on a phone, so `Greedy 1` becomes
/// `G1` and `Steve45` becomes `S` — the first character of each
/// whitespace-separated word. That handles the common shape (a human plus
/// numbered bots) without inventing anything to read.
///
/// If any two seats would end up with the same label, *every* seat falls
/// back to its full name rather than lengthening only the pair that clashed.
/// Abbreviating some names and not others is harder to read than
/// abbreviating none, and an ambiguous label is worse than a long one when
/// the whole point is to tell at a glance who is winning.
fn seat_labels(names: &[String]) -> Vec<String> {
    let short: Vec<String> = names
        .iter()
        .map(|name| {
            name.split_whitespace()
                .filter_map(|word| word.chars().next())
                .collect::<String>()
        })
        .collect();

    let mut seen: Vec<&str> = short.iter().map(String::as_str).collect();
    seen.sort_unstable();
    let all_distinct = {
        let before = seen.len();
        seen.dedup();
        seen.len() == before
    };

    if all_distinct && short.iter().all(|label| !label.is_empty()) {
        short
    } else {
        names.to_vec()
    }
}

/// The score a seat took on its last turn drawn. `None` for a seat that has not
/// played yet, which is different from one that scored nothing: a pass is "+0".
fn last_move_delta(moves: &[MoveRecord], seat: u8) -> Option<i32> {
    moves
        .iter()
        .rev()
        .find(|record| record.seat == seat && record.kind.is_turn())
        .map(|record| record.score_delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_views::*;
    use crate::state::{Composition, Playback};
    use game_wire::{FinalBonus, MoveKind, SeatRack};
    use std::collections::HashMap;

    #[test]
    fn a_seats_last_turn_gives_its_score() {
        let moves = [
            record(0, MoveKind::Place, 14),
            record(1, MoveKind::Pass, 0),
            record(0, MoveKind::Place, 39),
            record(0, MoveKind::RackAdjustment, -4),
        ];
        assert_eq!(last_move_delta(&moves, 0), Some(39));
        assert_eq!(last_move_delta(&moves, 1), Some(0), "a pass scores nothing");
        assert_eq!(last_move_delta(&moves, 2), None, "no turn yet");
    }

    #[test]
    fn seat_labels_abbreviate_to_initials() {
        let names = vec![
            "Steve45".to_string(),
            "Greedy 1".to_string(),
            "Greedy 2".to_string(),
            "Greedy 3".to_string(),
        ];
        assert_eq!(seat_labels(&names), vec!["S", "G1", "G2", "G3"]);
    }

    /// Abbreviating only the names that happen not to clash would leave a
    /// row mixing "S" with "Steve" and "Sam", which reads worse than either
    /// extreme. All or nothing.
    #[test]
    fn seat_labels_fall_back_to_full_names_when_any_would_collide() {
        let names = vec!["Steve".to_string(), "Sam".to_string()];
        assert_eq!(seat_labels(&names), vec!["Steve", "Sam"]);
    }

    #[test]
    fn seat_labels_handle_multi_word_and_non_ascii_names() {
        let names = vec!["Mary Jane Smith".to_string(), "José".to_string()];
        assert_eq!(seat_labels(&names), vec!["MJS", "J"]);
    }

    /// A name that is only whitespace yields an empty label, which would be
    /// an invisible seat. Falling back keeps every seat visible.
    #[test]
    fn seat_labels_fall_back_when_a_name_yields_nothing() {
        let names = vec!["   ".to_string(), "Greedy 1".to_string()];
        assert_eq!(seat_labels(&names), vec!["   ", "Greedy 1"]);
    }

    #[test]
    fn the_result_names_the_winner_the_tie_and_the_bonus() {
        let names = ["Alice".to_string(), "Bob".to_string()];
        let mut game = view("g", 1);
        add(&mut game, record(0, MoveKind::Place, 10));
        add(&mut game, record(1, MoveKind::Place, 10));
        game.status = GameStatus::Finished;
        assert_eq!(
            result(&game, &names),
            "Game over — it's a tie between Alice and Bob!"
        );
        game.winner_seat = Some(1);
        assert_eq!(result(&game, &names), "Game over — Bob won!");
        for (points, expected) in [
            (0, "Game over — Bob won!"),
            (
                8,
                "Game over — Bob won! Alice went out and picked up a 8-point bonus from the other players' racks.",
            ),
        ] {
            game.final_bonus = Some(FinalBonus { seat: 0, points });
            assert_eq!(result(&game, &names), expected);
        }
        game.status = GameStatus::Aborted;
        assert_eq!(result(&game, &names), "Game aborted.");
        for seat in &mut game.seats {
            seat.state = game_wire::SeatState::Claimed;
        }
        assert_eq!(result(&game, &names), "Game called off.");
    }

    #[test]
    fn the_line_under_the_board_follows_what_is_drawn() {
        let alice = player(ALICE);
        let none: HashMap<_, Composition> = HashMap::new();
        let mut game = view("g", 1);
        let said = |game: &GameView, playback: Option<&Playback>| {
            let names = short_names(&seats_of(game));
            turn_message(
                &Screen::new(game, Some(&alice), None, playback, &none),
                &names,
            )
        };
        assert_eq!(said(&game, None), "Your turn");
        place(&mut game, 0, 7, 7, "CAT", 10);
        game.current_seat = 1;
        assert_eq!(
            said(&game, None),
            "alice played CAT for 10. Waiting for bot"
        );
        add(&mut game, record(1, MoveKind::Pass, 0));
        game.current_seat = 0;
        assert_eq!(said(&game, None), "bot passed. Your turn");
        let behind = Playback {
            game: game.game_id.clone(),
            shown: 1,
        };
        assert_eq!(
            said(&game, Some(&behind)),
            "alice played CAT for 10. Waiting for bot"
        );
        // With two seats it says which of them is on turn (GAME-4).
        game.seats
            .push(playing(2, ALICE, SeatRack::Visible(rack("DOG", 0))));
        game.current_seat = 2;
        assert_eq!(said(&game, None), "bot passed. Your turn, as alice 3");
    }

    /// A game has one point for each player whose rating it changed.
    #[test]
    fn a_rating_change_is_this_games_and_says_both_ratings() {
        let point = |game: Option<&str>, before| RatingPointDto {
            game_id: game.map(str::to_string),
            edition: "official".into(),
            rating_before: before,
            rating_after: 1510.0,
            created_at: 0,
        };
        let game = GameId("g".into());
        for (name, points, expected) in [
            ("no history", vec![], None),
            (
                "another game's, and a deleted one's",
                vec![point(Some("h"), Some(1500.0)), point(None, Some(1500.0))],
                None,
            ),
            (
                "this game's",
                vec![
                    point(Some("h"), Some(1400.0)),
                    point(Some("g"), Some(1500.0)),
                ],
                Some((1500.0, 1510.0)),
            ),
            ("an older server's", vec![point(Some("g"), None)], None),
        ] {
            assert_eq!(rating_change(&points, &game), expected, "{name}");
        }
    }
}
