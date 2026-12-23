use dioxus::prelude::*;

/// What the last name lookup produced.
///
/// An enum rather than a list plus a flag, because the states are exclusive and
/// the old pair could not express one of them: a failed search left the list
/// empty and the flag untouched, rendering identically to "no such player".
/// Telling somebody their friend does not exist because a token expired is the
/// defect this shape prevents.
#[derive(Clone, PartialEq)]
enum NameSearch {
    /// Nothing to show: fewer than two characters, or a suggestion was taken.
    Idle,
    Matches(Vec<String>),
    NoMatch,
    Failed,
}

/// A "Named" seat's display-name input, with a live filtered dropdown of
/// matching registered players (`GET /players/search`) — verifying the
/// name actually exists is otherwise only enforced late, when the
/// invitation is actually sent (a 404 from `invite_player_to_game`/
/// `create_game`), which is a worse time to discover a typo than while
/// still typing.
/// Controlled-input style (`value` + `on_change`), not a raw `Signal<String>`
/// — the original pre-creation draft builder keeps its Named seat's name
/// inside a `Vec<AdditionalSeatDraft>` element, which a plain `Signal`
/// can't point into directly, so this needs to work through a callback
/// either way (a signal-backed caller just does `move |v| signal.set(v)`).
#[component]
pub fn NameAutocompleteInput(
    value: String,
    on_change: EventHandler<String>,
    server_url: String,
    token: Option<String>,
    placeholder: String,
) -> Element {
    let mut search = use_signal(|| NameSearch::Idle);

    let trigger_search = move |query: String| {
        let server_url = server_url.clone();
        let token = token.clone();
        spawn(async move {
            let trimmed = query.trim();
            if trimmed.len() < 2 {
                search.set(NameSearch::Idle);
                return;
            }
            search.set(
                match crate::app::search_players(&server_url, trimmed, token.as_deref()).await {
                    Ok(names) if names.is_empty() => NameSearch::NoMatch,
                    Ok(names) => NameSearch::Matches(names),
                    // A 401, a dropped connection, a changed URL, a body that
                    // will not parse. Previously this arm did not exist, so all
                    // of them left whatever was last on screen — usually
                    // nothing — and read exactly like "no such player".
                    Err(_) => NameSearch::Failed,
                },
            );
        });
    };

    rsx! {
        div { class: "name-autocomplete",
            input {
                class: "seat-draft-name-input",
                placeholder: "{placeholder}",
                value: "{value}",
                oninput: move |event| {
                    let query = event.value();
                    on_change.call(query.clone());
                    trigger_search(query);
                },
                // Leaving the field puts the suggestions away. The value is
                // already committed — `oninput` calls `on_change` on every
                // keystroke — so tabbing out needs to change nothing except
                // getting the list off the screen.
                //
                // Deliberately *not* submitting anything here. Blur fires when
                // you tab to the picker beside it or click anywhere else, and a
                // seat appearing because you looked away is a surprise, not a
                // shortcut. Enter is the deliberate act, and the form above
                // handles it.
                onblur: move |_| search.set(NameSearch::Idle),
            }
            // Tied to the field's current text, not just to the last search.
            // Adding a seat clears the value from outside this component, which
            // used to leave the dropdown standing over an empty box offering
            // matches for a name that was no longer there.
            if let (false, NameSearch::Matches(names)) = (value.trim().is_empty(), search()) {
                div { class: "name-autocomplete-dropdown",
                    for suggestion in names {
                        button {
                            class: "name-autocomplete-item",
                            r#type: "button",
                            // `onmousedown` (not `onclick`) so the
                            // selection registers before the input's own
                            // `onblur` would otherwise hide this dropdown
                            // first — there is no `onblur` here today, but
                            // this is the standard-enough pattern that
                            // adding one later won't silently break
                            // picking a suggestion.
                            onmousedown: move |event| {
                                event.prevent_default();
                                on_change.call(suggestion.clone());
                                search.set(NameSearch::Idle);
                            },
                            "{suggestion}"
                        }
                    }
                }
            } else if search() == NameSearch::NoMatch {
                span { class: "name-autocomplete-empty", "No matching player" }
            } else if search() == NameSearch::Failed {
                // Deliberately not phrased as a refusal. The lookup is a
                // convenience — the server resolves the name when the
                // invitation is sent, and enforces it there — so a failed
                // search should not imply the name is wrong or that sending is
                // pointless.
                span { class: "name-autocomplete-empty",
                    "Couldn't check names just now — type the full name and we'll confirm it when you send"
                }
            }
        }
    }
}
