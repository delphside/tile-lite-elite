use api::Reason;
use dioxus::core::Task;
use dioxus::prelude::*;
use std::collections::HashMap;
use std::time::Duration;

#[cfg(target_arch = "wasm32")]
use gloo_net::http::Request;

use crate::client::use_client;
use crate::components::auth_panel::AuthPanel;
use crate::components::games_panel::GamesPanel;
use crate::views::invitation::{InvitationPage, use_invitation};
use crate::views::{Home, ResetPassword, StatsView};

const MAIN_CSS: Asset = asset!("/assets/styling/main.css");
// The tab icon. Committed since 2026-07-07 and never served: with no
// `<link rel="icon">` the browser falls back to requesting `/favicon.ico`, and
// Caddy's SPA fallback answers every unmatched path with `index.html` — so the
// browser asked for an icon and got HTML, and showed nothing (#103).
//
// `asset!` emits a hashed filename inside the bundle, so `file_server` serves a
// real file before the fallback is reached and the bare path is never used.
const FAVICON: Asset = asset!("/assets/favicon.ico");
// Drawn by the same script as the favicon (#313).
const BRAND_MARK: Asset = asset!("/assets/brand-mark.png");
/// How often the background reconnect loop pings `/health` while the server is
/// unreachable, and the wait before a request is made again where the server
/// gives none (`Failure::retry_ms`).
const RECONNECT_POLL_SECS: u64 = 3;
/// How long "retrying..." stays up after a failed probe, before the
/// countdown to the next one starts.
///
/// A failed probe returns in milliseconds — a refused connection, or a 502
/// straight from Caddy — so without this it is gone before it can be read.
/// Nothing is slowed: the attempt has already happened, and a *successful*
/// probe leaves immediately rather than waiting the label out.
const PROBE_LABEL_MS: u64 = 800;
/// How often the games list (and with it, unread-chat mail icons) is
/// re-fetched in the background. The live WebSocket only covers the one
/// game currently open, so activity in any other game — a new chat
/// message, an opponent's move — wouldn't otherwise show up until the
/// player manually hits Refresh.
const GAME_LIST_POLL_MS: u64 = 10_000;
/// Extra attempts `with_network_retry` makes after an initial failed one —
/// covers a single dropped mobile-network request without the user having
/// to notice a "Can't reach the server" message and retry by hand.
const NETWORK_RETRY_ATTEMPTS: u32 = 2;
/// Delay before each retry in `with_network_retry`.
const NETWORK_RETRY_DELAY_MS: u64 = 700;

/// Whether the app can currently reach the backend at all — set by the
/// HTTP helpers (`get_json`/`post_json`) and the WebSocket subscription the
/// moment either one fails at the network level (server unreachable, not a
/// legitimate rejection response), and cleared the moment either succeeds.
/// Read from anywhere (the topbar indicator, the button-disabling checks,
/// the background reconnect loop) without threading it through props.
pub(crate) static IS_ONLINE: GlobalSignal<bool> = Signal::global(|| true);

/// Which half of the retry cycle the reconnect loop is in, so the offline
/// indicator can say so.
///
/// A static "reconnecting..." looks identical to a frozen app. What tells
/// someone it is alive is the message *changing* — and that used to happen
/// only as a side effect of `mark_offline` writing `IS_ONLINE` on every
/// failed request, re-rendering the banner. That worked, but by accident:
/// anyone tidying that write to match `mark_online`'s guarded one would have
/// deleted the feedback without noticing. This makes it deliberate, and says
/// something truer than a flicker — that attempts are being made and are
/// failing.
#[derive(Clone, Copy, PartialEq)]
enum ReconnectPhase {
    /// An attempt is in flight right now.
    Probing,
    /// Counting down to the next attempt, this many seconds to go.
    ///
    /// A countdown rather than a static "waiting": it is legible the whole
    /// time, so nothing has to be caught mid-flash, and its reset to the
    /// top is what tells you an attempt just happened and failed. That is
    /// the signal the original accidental flicker was carrying, made
    /// explicit and readable.
    WaitingFor(u64),
}

static RECONNECT_PHASE: GlobalSignal<ReconnectPhase> = Signal::global(|| ReconnectPhase::Probing);

#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn sleep_ms(ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn sleep_ms(ms: u64) {
    gloo_timers::future::TimeoutFuture::new(ms as u32).await;
}

#[component]
pub fn RootApp() -> Element {
    // Web: set (even to an empty string) at build time — empty means "same
    // origin as whatever page this was served from" (see `websocket_url`),
    // used by the container deployment where a reverse proxy serves both
    // the static build and the API from one host. Unset (the default for
    // local dev, where `dx serve`'s web client and the backend run as two
    // separate origins) falls back to the explicit dev address.
    #[cfg(target_arch = "wasm32")]
    let server_url = option_env!("TILE_LITE_ELITE_API_BASE_URL")
        .map(str::to_string)
        .unwrap_or_else(|| "http://127.0.0.1:3000".to_string());

    // Desktop has no browser origin to derive from, so it resolves from
    // `crate::config` instead: a compiled-in default environment, with a
    // `--server-url`/`--env` CLI override (see `main.rs` and `config.rs`).
    #[cfg(not(target_arch = "wasm32"))]
    let server_url = crate::config::server_url();
    let client = {
        let server_url = server_url.clone();
        use_client(move || server_url)
    };
    let mut session = client.session;
    let mut info_message = client.info_message;
    let error_message = client.error_message;
    // Per-game "last seen chat message" watermark, for the unread-messages
    // indicator in the games list — purely local to this device/browser,
    // no server-side read-receipt concept. Loaded once at startup; kept in
    // sync with local storage by the reactive block below.
    let mut chat_watermarks: Signal<HashMap<String, i64>> =
        use_signal(|| crate::local_storage::load_chat_watermarks().last_seen);
    let mut show_stats = use_signal(|| false);
    // A stored session the server has not been able to answer for yet.
    let mut is_checking_session = use_signal(|| false);
    // Whether anybody is signed in, once a stored session has been asked about.
    let mut is_session_known = use_signal(|| crate::local_storage::load_token().is_none());
    let invitation = use_invitation(client, is_session_known);

    use_hook(|| {
        let server_url = server_url.clone();
        spawn(async move {
            if !apply_version_check(
                check_api_version(&server_url).await,
                info_message,
                error_message,
            ) {
                is_session_known.set(true);
                return;
            }
            while let Some(token) = crate::local_storage::load_token() {
                let answer = validate_session(&server_url, &token).await;
                if client.token_now().is_some() {
                    // Somebody has signed in by hand meanwhile.
                    is_checking_session.set(false);
                    is_session_known.set(true);
                    return;
                }
                if crate::local_storage::load_token().as_deref() != Some(&token) {
                    // The answer is about a token since put away.
                    continue;
                }
                match answer {
                    Ok(player) => {
                        // A new session: whatever 401'd before was the old
                        // one, and leaving the flag set would have this session
                        // cleared out from under it.
                        *SESSION_INVALID.write() = false;
                        session.set(Some(api::PlayerSessionDto {
                            player_id: player.id,
                            session_token: token,
                            display_name: player.display_name,
                            email: player.email,
                        }));
                        break;
                    }
                    // The server no longer takes this token: drop it from both
                    // stores, but keep any remembered display name.
                    Err(Failure::NotSignedIn | Failure::SessionEnded) => {
                        crate::local_storage::clear_session();
                        break;
                    }
                    // Nothing was said about the token, so it is asked again.
                    Err(failure) => {
                        is_checking_session.set(true);
                        sleep_ms(failure.retry_ms().unwrap_or(RECONNECT_POLL_SECS * 1000)).await;
                    }
                }
            }
            is_checking_session.set(false);
            is_session_known.set(true);
            client.take_back_new_games();
            client.reload();
        });
        // The live socket covers only the open game, so the list is read again
        // every so often for the others. Errors are dropped: a dead session is
        // handled below whichever request meets the 401, and the next read
        // retries anything else.
        spawn(async move {
            loop {
                sleep_ms(GAME_LIST_POLL_MS).await;
                let _ = client.for_this_session(client.load_games()).await;
            }
        });
    });

    // Once we know we're offline (see `mark_offline`/`IS_ONLINE`), keep pinging
    // `/health` in the background until it answers, then read again whatever
    // was on screen: the server does not replay to a new socket what an old one
    // missed, and the games list has no socket at all.
    let mut is_reconnecting = use_signal(|| false);
    {
        let server_url = server_url.clone();
        use_effect(move || {
            // Subscribe to IS_ONLINE (we want to re-run when it flips), but read
            // the `is_reconnecting` guard with `.peek()` so we DON'T subscribe to
            // a signal this same effect also writes below — a tracked read + write
            // of one signal makes the effect re-trigger itself (Dioxus flags it as
            // a "read and write in the same scope" loop). `.peek()` keeps it as a
            // plain re-entrancy guard.
            if IS_ONLINE() || *is_reconnecting.peek() {
                return;
            }
            is_reconnecting.set(true);
            let server_url = server_url.clone();
            spawn(async move {
                loop {
                    *RECONNECT_PHASE.write() = ReconnectPhase::Probing;
                    // Recovery is never delayed: a successful probe leaves
                    // immediately, without waiting out the label.
                    if check_server_reachable(&server_url).await {
                        break;
                    }
                    sleep_ms(PROBE_LABEL_MS).await;
                    for remaining in (1..=RECONNECT_POLL_SECS).rev() {
                        *RECONNECT_PHASE.write() = ReconnectPhase::WaitingFor(remaining);
                        sleep_ms(1000).await;
                    }
                }
                *IS_ONLINE.write() = true;
                info_message.set(Some("Reconnected — catching up...".to_string()));
                client.reload_after_reconnect().await;
                // A reconnect usually means the server was redeployed, which
                // may have changed its api version. Re-check now so a tab left
                // open across a deploy warns (minor skew) or blocks (major)
                // just like a fresh load. Applied after the reload because a
                // successful load clears `info_message`, which would otherwise
                // bury a soft skew notice.
                apply_version_check(
                    check_api_version(&server_url).await,
                    info_message,
                    error_message,
                );
                // A reconnect almost always means a deploy just happened, so
                // this is where a new client build shows up. Checked on its
                // own rather than only when the api version moved: the api
                // version describes the wire contract, and a client can
                // change without it — a bug fix in `crates/ui` has no
                // business touching it, and used to reach nobody who already
                // had the app open. `version.txt` holds the web container's
                // build id, so this reloads exactly when there is different
                // code to run.
                #[cfg(target_arch = "wasm32")]
                watch_for_new_bundle(info_message, None);
                is_reconnecting.set(false);
            });
        });
    }

    // One socket, for the open game and this session. The memo is what makes
    // it one: a display name changed, or the same game opened again, leaves
    // both as they were and the socket alone.
    let watching = use_memo(move || client.selected().zip(client.token()));
    let mut watcher = use_hook(|| CopyValue::new(None::<Task>));
    use_effect(move || {
        let watching = watching();
        if let Some(previous) = watcher.write().take() {
            previous.cancel();
        }
        if let Some((game, token)) = watching {
            watcher.set(Some(spawn(client.watch(game, Some(token)))));
        }
    });

    let language = use_memo(move || client.view().map(|view| view.language));
    use_effect(move || {
        if let Some(language) = language() {
            client.need_dictionary(language);
        }
    });

    // The reacting half of the build-id header. `note_server_build` records that
    // a response came from a different build; this decides what to do about it,
    // because it has the signals to say so and a request helper does not.
    //
    // It does not reload on the header. That describes the *server*, and the
    // bundle comes from a different container — inside a deploy window the
    // server is already new while the old bundle is still being served, so
    // reloading would fetch the old bundle, see the header again, and loop.
    // `watch_for_new_bundle` polls `/version.txt`, which is served alongside
    // the bundle and therefore knows what is actually being served, and
    // reloads only once they differ.
    //
    // So the header supplies the trigger this check never had: it used to hang
    // off offline-recovery, which meant it reached nobody who had not first
    // lost the server and got it back.
    #[cfg(target_arch = "wasm32")]
    use_effect(move || {
        if build_differs(SERVER_BUILD().as_deref(), CLIENT_BUILD_ID) {
            watch_for_new_bundle(client.info_message, None);
        }
    });

    // A tab that becomes visible again checks for a new bundle at once, rather
    // than whenever it next happens to make a request: a backgrounded tab (a
    // phone's, above all) is throttled or frozen across a deploy, and a signed-
    // out one makes no requests at all to notice with.
    //
    // The JS listener only counts; the work is in the effect below, which runs
    // inside the Dioxus runtime where `spawn` and the global signals exist.
    #[cfg(target_arch = "wasm32")]
    let became_visible = use_signal(|| 0u32);
    #[cfg(target_arch = "wasm32")]
    use_hook(move || on_page_visible(became_visible));
    #[cfg(target_arch = "wasm32")]
    {
        let server_url = server_url.clone();
        use_effect(move || {
            if became_visible() == 0 {
                return;
            }
            let server_url = server_url.clone();
            spawn(async move {
                // `/health` first, for its build-id header: it refreshes
                // `SERVER_BUILD`, which a signed-out tab otherwise holds from
                // its first load. The watcher compares that against the served
                // bundle, and a stale value reads as a deploy in progress, so
                // it would give up without reloading.
                check_api_version(&server_url).await;
                let served = fetch_web_build_id().await;
                if should_watch_after_visible(served.as_deref(), CLIENT_BUILD_ID) {
                    watch_for_new_bundle(client.info_message, None);
                }
            });
        });
    }

    // Session death, handled once wherever it is noticed.
    //
    // It used to be handled only inside the games-list poll, so whether a dead
    // session cleared up depended on which request happened to meet the 401
    // first. Any other one turned it into an error string and showed it, over a
    // board that was still on screen — the account was gone and the app looked
    // like it was working.
    use_effect(move || {
        // `session.peek()`, not `session()`: this effect must not subscribe to
        // the signal it is about to clear. And it must not write
        // `SESSION_INVALID` either — reading and writing one signal in a single
        // effect is the "read and write in the same scope" loop Dioxus flags,
        // which the reconnect effect above already guards against with `peek`.
        //
        // Nothing resets the flag here. Clearing sets `session` to `None`, so
        // this condition stops holding on its own; the flag is cleared where a
        // *new* session is established, which is the moment it stops being true.
        if SESSION_INVALID() && session.peek().is_some() {
            crate::local_storage::clear_session();
            client.sign_out();
        }
    });

    // The watermark advances when the messages have been *seen*, not when they
    // arrive. It used to advance the instant a message arrived into an open
    // game — "watching the panel counts as reading it" — which marked as read
    // every message that landed in a panel scrolled off the bottom of a phone,
    // or into a tab in the background. That is the defect (#86); the clock
    // below is what replaces it.
    {
        let mut clock = use_signal(crate::seen_clock::SeenClock::new);
        // When each message arrived, measured on the clock above rather than on
        // the wall — so a message ages only while the chat is actually in front
        // of somebody. Memory only: the watermark is what persists, and this is
        // rebuilt from it whenever a game is opened.
        let mut arrived_at = use_signal(HashMap::<String, i64>::new);
        let mut watching_game = use_signal(|| None::<String>);

        // One ticker, sampling. An observer would be the tidier way to learn
        // about visibility, but a clock has to be ticked anyway to notice that
        // it has finished — so a single 500ms sample that reads visibility and
        // advances the clock is one mechanism rather than two, and cheap enough
        // at that rate.
        let mut seen_ticker_started = use_signal(|| false);
        if !seen_ticker_started() {
            seen_ticker_started.set(true);
            spawn(async move {
                loop {
                    sleep_ms(500).await;
                    let now_ms = now_millis();
                    let visible = chat_messages_are_visible();
                    *CHAT_IS_VISIBLE.write() = visible;

                    // Advance the accumulator first, so everything below reads
                    // the same instant. Done before the open-game check,
                    // because the indicator now covers every game and must
                    // keep working with none open.
                    clock.with_mut(|c| {
                        if visible {
                            c.became_visible(now_ms);
                        } else {
                            c.became_hidden(now_ms);
                        }
                    });
                    let visible_ms = clock.peek().visible_ms(now_ms);
                    *CHAT_VISIBLE_MS.write() = visible_ms;

                    // A scroll asked for before its game had loaded.
                    if *SCROLL_CHAT_PENDING.peek() && chat_panel_exists() {
                        scroll_chat_into_view();
                        *SCROLL_CHAT_PENDING.write() = false;
                    }

                    let Some(current_game) = client.view() else {
                        // Nothing open, so no message is ageing — but other
                        // games can still be unread, and this indicator now
                        // speaks for all of them.
                        let marks = chat_watermarks();
                        let any = client.games.read().games.iter().any(|summary| {
                            unread_for(
                                summary.last_message_received_at,
                                marks.get(&summary.id.0).copied(),
                            )
                        });
                        if *HAS_UNREAD_CHAT.peek() != any {
                            *HAS_UNREAD_CHAT.write() = any;
                        }
                        if *UNREAD_IS_THIS_GAME.peek() {
                            *UNREAD_IS_THIS_GAME.write() = false;
                        }
                        let target = client.games.read().games.iter().find_map(|summary| {
                            unread_for(
                                summary.last_message_received_at,
                                marks.get(&summary.id.0).copied(),
                            )
                            .then(|| summary.id.0.clone())
                        });
                        if *UNREAD_GAME_ID.peek() != target {
                            *UNREAD_GAME_ID.write() = target;
                        }
                        continue;
                    };

                    // Switching games drops the stamps: they are readings of a
                    // clock, and the messages they described are gone from view.
                    if watching_game() != Some(current_game.game_id.0.clone()) {
                        watching_game.set(Some(current_game.game_id.0.clone()));
                        arrived_at.with_mut(|m| m.clear());
                    }

                    let watermark = chat_watermarks().get(&current_game.game_id.0).copied();
                    let viewer = client.viewer();

                    // Stamp anything not seen before with the clock's reading
                    // now. Messages already under the watermark were read in an
                    // earlier session and must not start again, so they are
                    // stamped far enough back to be seen immediately.
                    arrived_at.with_mut(|marks| {
                        for message in &current_game.messages {
                            if marks.contains_key(&message.id) {
                                continue;
                            }
                            let already_read =
                                watermark.is_some_and(|seen| message.created_at <= seen);
                            marks.insert(
                                message.id.clone(),
                                if already_read {
                                    visible_ms - crate::seen_clock::SEEN_AFTER_MS
                                } else {
                                    visible_ms
                                },
                            );
                        }
                    });
                    *CHAT_MESSAGE_ARRIVED_AT.write() = arrived_at();

                    // The watermark is the newest message that has had its ten
                    // seconds. Monotonic, because an earlier arrival has an
                    // earlier stamp to beat — which is what lets one high-water
                    // mark stand for per-message state.
                    let stamps = arrived_at();
                    let mut seen_now = watermark;
                    let seen_upto = current_game
                        .messages
                        .iter()
                        .filter(|m| {
                            stamps
                                .get(&m.id)
                                .is_some_and(|at| clock.peek().is_seen(*at, now_ms))
                        })
                        .map(|m| m.created_at)
                        .max();
                    if let Some(seen_upto) = seen_upto
                        && watermark != Some(seen_upto)
                    {
                        seen_now = Some(seen_upto);
                        chat_watermarks.with_mut(|marks| {
                            marks.insert(current_game.game_id.0.clone(), seen_upto);
                        });
                        crate::local_storage::save_chat_watermarks(
                            &crate::local_storage::StoredChatWatermarks {
                                last_seen: chat_watermarks(),
                            },
                        );
                    }

                    // One rule for "is anything unread", shared with the games
                    // list: the newest message somebody else sent, later than
                    // the watermark. Derived here from the *live* messages
                    // rather than from the polled summary, which is up to
                    // GAME_LIST_POLL_MS stale — ten seconds is far too long for
                    // an indicator that should appear as the message does.
                    //
                    // Equivalent to asking whether any received message is
                    // still inside its own ten seconds, because completion is
                    // monotonic in arrival order. Stated once rather than
                    // derived twice, so a later change cannot make the two
                    // icons disagree.
                    let last_received = current_game
                        .messages
                        .iter()
                        .filter(|m| {
                            viewer.as_ref().is_some_and(|viewer| {
                                m.is_received_by(viewer, &current_game.creator)
                            })
                        })
                        .map(|m| m.created_at)
                        .max();
                    // **Any** game, not just the open one. The games you are
                    // not looking at are the ones worth alerting about; an
                    // indicator that only ever spoke for the game already in
                    // front of you told you what you could see.
                    //
                    // The open game answers from live messages, every other
                    // from its summary — one rule, applied per game, then OR'd.
                    let marks = chat_watermarks();
                    let here = unread_for(last_received, seen_now);
                    if *UNREAD_IS_THIS_GAME.peek() != here {
                        *UNREAD_IS_THIS_GAME.write() = here;
                    }
                    let elsewhere = client.games.read().games.iter().find_map(|s| {
                        (s.id != current_game.game_id
                            && unread_for(s.last_message_received_at, marks.get(&s.id.0).copied()))
                        .then(|| s.id.0.clone())
                    });
                    let unread = here || elsewhere.is_some();
                    // This game first: if both are unread, the one in front of
                    // you is the one a click should reach.
                    let target = if here {
                        Some(current_game.game_id.0.clone())
                    } else {
                        elsewhere
                    };
                    if *UNREAD_GAME_ID.peek() != target {
                        *UNREAD_GAME_ID.write() = target;
                    }
                    if *HAS_UNREAD_CHAT.peek() != unread {
                        *HAS_UNREAD_CHAT.write() = unread;
                    }
                }
            });
        }
    }

    // Shown in the top bar so you can always tell which build and wire contract
    // this client is. These are the client's own compiled constants
    // (`crate::app_version()` includes the +build-sha on deployed builds), not
    // what GET /health reports: the two agree only when both came from one
    // build, and part when switching branches under `dx serve` rebuilds the
    // client and not the server. A dev build therefore adds the server's, from
    // the last /health answer, so the difference can be seen, and so does any
    // build where the server names the version under test.
    let version_line = version_line(
        &crate::app_version(),
        SERVER_HEALTH().as_ref(),
        cfg!(debug_assertions),
    );

    let stats_server_url = server_url.clone();

    let log_out = {
        let server_url = server_url.clone();
        use_callback(move |()| {
            // Delete the session server-side now: the precise "logged out"
            // signal (idle expiry is only the fallback for sessions never
            // explicitly closed). Best-effort: local state is cleared below
            // whether or not this reaches the server.
            if let Some(token) = client.token() {
                let server_url = server_url.clone();
                spawn(async move {
                    logout(&server_url, &token).await;
                });
            }
            crate::local_storage::clear_session();
            client.sign_out();
            info_message.set(Some("Logged out".to_string()));
        })
    };

    rsx! {
        document::Link { rel: "stylesheet", href: MAIN_CSS }
        document::Link { rel: "icon", href: FAVICON }

        if let Some(token) = reset_password_token_from_url() {
            ResetPassword { server_url: server_url.clone(), token }
        } else {
            div { class: "app-shell",
                header { class: "topbar",
                    div { class: "topbar-product",
                        // The name is beside it, so it says nothing of its own to a
                        // screen reader.
                        img { class: "topbar-mark", src: BRAND_MARK, alt: "" }
                        div { class: "topbar-brand",
                            p { class: "topbar-kicker", "Tile Lite Elite" }
                            p { class: "topbar-version", "{version_line}" }
                        }
                    }
                    if !IS_ONLINE() {
                        span { class: "offline-indicator",
                            match RECONNECT_PHASE() {
                                ReconnectPhase::Probing => "Can't reach the server — retrying...".to_string(),
                                ReconnectPhase::WaitingFor(secs) => {
                                    format!("Can't reach the server — retrying in {secs}s...")
                                }
                            }
                        }
                    }
                    AuthPanel {
                        server_url: server_url.clone(),
                        session: session(),
                        is_behind_invitation: invitation.comes_before_signing_in(),
                        invite_notice: invitation.notice(),
                        on_back_to_invitation: invitation
                            .is_signing_in()
                            .then(|| EventHandler::new(move |()| invitation.stop_signing_in())),
                        is_checking_session: is_checking_session(),
                        on_authenticated: move |(new_session, remember, stay): (api::PlayerSessionDto, bool, bool)| {
                            crate::local_storage::save_authenticated(
                                remember.then(|| new_session.display_name.clone()),
                                &new_session.session_token,
                                stay,
                            );
                            // As at the start: a fresh session invalidates the flag.
                            *SESSION_INVALID.write() = false;
                            session.set(Some(new_session));
                            client.take_back_new_games();
                            client.reload();
                            invitation.on_signed_in();
                        },
                        on_logout: log_out,
                        on_password_changed: move |_| {
                            // The server invalidates every session for this
                            // player on a password change, including the one
                            // that made the request — so the client just needs
                            // to drop its own local copy, same as a manual
                            // logout, and prompt a fresh login.
                            crate::local_storage::clear_session();
                            client.sign_out();
                            info_message.set(Some("Password changed — please log in again.".to_string()));
                        },
                        on_details_updated: move |updated: api::PlayerDto| {
                            session.with_mut(|current| {
                                if let Some(current) = current {
                                    current.display_name = updated.display_name;
                                    current.email = updated.email;
                                }
                            });
                            info_message.set(Some("Details updated".to_string()));
                        },
                        on_open_stats: move |_| show_stats.set(true),
                    }
                }

                if let Some(current) = session().filter(|_| show_stats()) {
                    div { class: "modal-backdrop",
                        div { class: "modal-card stats-card",
                            StatsView {
                                server_url: stats_server_url,
                                player_id: Some(current.player_id),
                                token: Some(current.session_token),
                                on_close: move |_| show_stats.set(false),
                            }
                        }
                    }
                }

                InvitationPage {
                    invitation,
                    is_checking_session: is_checking_session(),
                    on_log_out: log_out,
                }

                div { class: "workspace-shell",
                    // Keyed by account, so that what one has half written in
                    // it is not there for the next.
                    for account in [client.viewer()] {
                        GamesPanel {
                            key: "{account:?}",
                            client,
                            chat_watermarks: chat_watermarks(),
                        }
                    }
                    Home {
                        client,
                        on_show_unread: move |_| {
                            // The icon promises messages, so it delivers them —
                            // switching game if that is where they are.
                            let Some(target) = UNREAD_GAME_ID().map(game_wire::GameId) else {
                                return;
                            };
                            if client.selected().as_ref() == Some(&target) {
                                scroll_chat_into_view();
                                return;
                            }
                            // Elsewhere: open it, then scroll once it has
                            // rendered, which is what SCROLL_CHAT_PENDING is
                            // for.
                            *SCROLL_CHAT_PENDING.write() = true;
                            client.select(target);
                        },
                    }
                }
            }
        }
    }
}

/// Minimal percent-encoding for a single query-string value — just enough
/// to keep a display name with a space or other reserved character (`&`,
/// `#`, `+`, ...) from corrupting the `?q=` query string it's placed into.
/// No crate already in this workspace does this for the client (`reqwest`/
/// `gloo-net` both expect the caller to have a well-formed URL already).
fn url_encode_query_param(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

pub(crate) async fn search_players(
    server_url: &str,
    query: &str,
    token: Option<&str>,
) -> Result<Vec<String>, String> {
    get_json_auth(
        &format!(
            "{server_url}/players/search?q={}",
            url_encode_query_param(query)
        ),
        token,
    )
    .await
}

pub(crate) async fn fetch_player_stats(
    server_url: &str,
    player_id: &str,
    token: Option<&str>,
) -> Result<api::PlayerStatsDto, String> {
    get_json_auth(&format!("{server_url}/players/{player_id}/stats"), token).await
}

pub(crate) async fn fetch_player_rating_history(
    server_url: &str,
    player_id: &str,
    token: Option<&str>,
) -> Result<Vec<api::RatingPointDto>, String> {
    get_json_auth(
        &format!("{server_url}/players/{player_id}/rating-history"),
        token,
    )
    .await
}

/// Sentinel error returned by the authenticated GET path on a `401`, so the
/// games-list poll can tell "the session is gone server-side" apart from an
/// ordinary request failure and drop to the login modal instead of retrying
/// forever.
/// Returned by any request that gets a 401, and matched by the handler that
/// clears the session.
///
/// It reads as a sentence rather than as `__session_invalid__`, because it
/// leaks: a dozen callers do `error_message.set(Some(error))` with no idea this
/// value is special, and until they all route through `SESSION_INVALID`
/// below, one of them will occasionally win the race and put this on screen.
/// Observed on 2026-08-11 as `__session_invalid__` sitting above the board.
/// A sentinel that is also a decent message costs nothing and cannot embarrass
/// anybody.
pub(crate) const SESSION_INVALID_MESSAGE: &str = "Your session has ended — please sign in again.";

/// Set the moment any request is told the session is invalid.
///
/// The clearing itself needs signals a request helper does not have, so this
/// records the fact and the app effect acts on it — the same split as
/// `SERVER_BUILD`. Before this, session death was only handled where the
/// games-list poll happened to notice it first; every other caller turned a
/// 401 into a string and showed it, leaving a dead session apparently working
/// behind a stale board.
pub(crate) static SESSION_INVALID: GlobalSignal<bool> = Signal::global(|| false);

/// A 401 on a request that carried no token: this needed signing in, which is
/// not the same as a session having ended. Kept separate so nothing mistakes an
/// ordinary signed-out state for something going wrong.
pub(crate) const NOT_SIGNED_IN_MESSAGE: &str = "Sign in to do that.";

/// Best-effort explicit log-out: asks the server to delete this session now.
/// The caller clears its local state regardless, so a failure (offline,
/// already-gone) just means the row gets cleaned up later by idle expiry —
/// nothing for the UI to react to.
pub(crate) async fn logout(server_url: &str, token: &str) {
    let _ = post_no_content(&format!("{server_url}/auth/logout"), Some(token), &()).await;
}

pub(crate) async fn register_player(
    server_url: &str,
    display_name: &str,
    email: &str,
    password: &str,
    stay_logged_in: bool,
    retry_message: Signal<Option<String>>,
) -> Result<api::PlayerSessionDto, String> {
    let request = api::RegisterPlayerRequest {
        display_name: display_name.to_string(),
        email: email.to_string(),
        password: password.to_string(),
        stay_logged_in,
    };
    let url = format!("{server_url}/auth/register");
    with_network_retry(retry_message, || post_json(&url, None, &request)).await
}

pub(crate) async fn login_player(
    server_url: &str,
    display_name: &str,
    password: &str,
    stay_logged_in: bool,
    retry_message: Signal<Option<String>>,
) -> Result<api::PlayerSessionDto, String> {
    let request = api::LoginPlayerRequest {
        display_name: display_name.to_string(),
        password: password.to_string(),
        stay_logged_in,
    };
    let url = format!("{server_url}/auth/login");
    with_network_retry(retry_message, || post_json(&url, None, &request)).await
}

pub(crate) async fn change_password(
    server_url: &str,
    token: &str,
    current_password: &str,
    new_password: &str,
) -> Result<(), String> {
    let request = api::ChangePasswordRequest {
        current_password: current_password.to_string(),
        new_password: new_password.to_string(),
    };
    post_no_content(
        &format!("{server_url}/auth/change-password"),
        Some(token),
        &request,
    )
    .await
}

pub(crate) async fn update_player_details(
    server_url: &str,
    token: &str,
    display_name: &str,
    email: &str,
) -> Result<api::PlayerDto, String> {
    let request = api::UpdatePlayerDetailsRequest {
        display_name: Some(display_name.to_string()),
        email: Some(email.to_string()),
    };
    post_json(
        &format!("{server_url}/auth/update-details"),
        Some(token),
        &request,
    )
    .await
}

pub(crate) async fn request_password_reset(server_url: &str, email: &str) -> Result<(), String> {
    let request = api::RequestPasswordResetRequest {
        email: email.to_string(),
    };
    post_no_content(
        &format!("{server_url}/auth/forgot-password"),
        None,
        &request,
    )
    .await
}

pub(crate) async fn reset_password(
    server_url: &str,
    token: &str,
    new_password: &str,
) -> Result<(), String> {
    let request = api::ResetPasswordRequest {
        token: token.to_string(),
        new_password: new_password.to_string(),
    };
    post_no_content(&format!("{server_url}/auth/reset-password"), None, &request).await
}

async fn validate_session(
    server_url: &str,
    session_token: &str,
) -> Result<api::PlayerDto, Failure> {
    let request = api::ValidateSessionRequest {
        session_token: session_token.to_string(),
    };
    post(&format!("{server_url}/auth/validate"), None, &request).await
}

/// A bare reachability probe — unlike `get_json`, doesn't care about the
/// response body (the `/health` endpoint returns plain text, not JSON),
/// only whether a response came back at all. Used by the reconnect loop to
/// poll without spamming `mark_offline`/`mark_online` state churn on every
/// attempt.
#[cfg(not(target_arch = "wasm32"))]
async fn check_server_reachable(server_url: &str) -> bool {
    // `.is_ok()` would accept a 502: the request succeeded, it just carried
    // a failure status. That made the recovery poll declare the server back
    // on its first proxy error, flip `IS_ONLINE` true and stop retrying —
    // the second half of the stuck-tab bug.
    reqwest::Client::new()
        .get(format!("{server_url}/health"))
        .send()
        .await
        .map(|response| response.status().is_success())
        .unwrap_or(false)
}

#[cfg(target_arch = "wasm32")]
async fn check_server_reachable(server_url: &str) -> bool {
    // See the native twin above: a 502 is an `Ok` response, so this has to
    // look at the status, not merely at whether a response arrived.
    Request::get(&format!("{server_url}/health"))
        .send()
        .await
        .map(|response| response.ok())
        .unwrap_or(false)
}

/// Result of comparing this client's compiled-in `api::API_VERSION`
/// against what the server reported at `/health` on first connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VersionCheck {
    Compatible,
    /// Non-breaking drift — old client still works, just without whatever
    /// the newer/older side added. Worth a soft, non-blocking notice.
    MinorMismatch {
        server: api::ApiVersion,
        client: api::ApiVersion,
    },
    /// Breaking drift — this client build can't be trusted to talk to this
    /// server correctly. Should block further use, not just warn.
    MajorMismatch {
        server: api::ApiVersion,
        client: api::ApiVersion,
    },
    /// `/health` didn't answer at all — not a version problem, the normal
    /// offline/reachability handling elsewhere in bootstrap covers it.
    Unreachable,
}

/// How to update, phrased for the platform this build targets: a web client
/// updates by reloading the page (it gets a fresh static bundle from the
/// server); a desktop client needs a new download/install. No download link
/// yet — there's no download page to point at (see the follow-up notes); the
/// message stays generic until there is.
fn update_hint_hard() -> &'static str {
    #[cfg(feature = "desktop")]
    {
        "A newer version is available — please download and install the latest desktop client to continue."
    }
    #[cfg(not(feature = "desktop"))]
    {
        "Please refresh your browser to load the latest version."
    }
}

fn update_hint_soft() -> &'static str {
    #[cfg(feature = "desktop")]
    {
        "some features may be unavailable until you update the desktop client."
    }
    #[cfg(not(feature = "desktop"))]
    {
        "some features may be unavailable until you refresh your browser."
    }
}

fn compare_api_version(server: api::ApiVersion, client: api::ApiVersion) -> VersionCheck {
    if server.major != client.major {
        VersionCheck::MajorMismatch { server, client }
    } else if server.minor != client.minor {
        VersionCheck::MinorMismatch { server, client }
    } else {
        VersionCheck::Compatible
    }
}

/// Checked at the start of bootstrap, before anything else talks to the
/// server, on reconnect, and when the page becomes visible: see the call
/// sites in `RootApp`. Also keeps the answer in `SERVER_HEALTH`.
async fn check_api_version(server_url: &str) -> VersionCheck {
    match get_json::<api::HealthDto>(&format!("{server_url}/health")).await {
        Ok(health) => {
            let check = compare_api_version(health.api_version, api::API_VERSION);
            // Kept, not dropped: the top bar may show what the server said
            // about itself.
            *SERVER_HEALTH.write() = Some(health);
            check
        }
        Err(_) => VersionCheck::Unreachable,
    }
}

/// The server's own answer to the latest `/health`, which `check_api_version`
/// reads on first connect, on reconnect and when the page becomes visible.
/// `version_line` says when the top bar shows it.
static SERVER_HEALTH: GlobalSignal<Option<api::HealthDto>> = Signal::global(|| None);

/// The top bar's line of versions: the client's own, and the server's as well
/// on a development build or where the server names the version under test,
/// which then comes first (71-07, *Naming the version under test*).
fn version_line(client: &str, health: Option<&api::HealthDto>, is_development: bool) -> String {
    let test_version = health.and_then(|health| health.test_version.clone());
    let server = health
        .filter(|_| is_development || test_version.is_some())
        .map(|health| {
            format!(
                "server app {} · api {}",
                health.app_version, health.api_version
            )
        });
    let client = format!("client app {client} · api {}", api::API_VERSION);
    let parts: Vec<String> = [test_version, Some(client), server]
        .into_iter()
        .flatten()
        .collect();
    parts.join(" · ")
}

/// Respond to a `VersionCheck` and report whether the client should keep
/// talking to the server. Shared by the initial bootstrap and the
/// reconnect-recovery loop, so a tab left open across a deploy reacts just
/// like a fresh load instead of silently running a stale client. Returns
/// `false` only on a breaking (major) mismatch, where the caller should stop.
///
/// The response differs by platform because the *remedy* does. On the web,
/// fixing either kind of skew is the same act and costs the user nothing —
/// reload, and the origin serves the current bundle — so the client just does
/// it (via `watch_for_new_bundle`) rather than nagging someone to press a key
/// we can press ourselves. On desktop the remedy is a download and install,
/// which genuinely needs the user, so it keeps the banners.
fn apply_version_check(
    check: VersionCheck,
    mut info_message: Signal<Option<String>>,
    mut error_message: Signal<Option<String>>,
) -> bool {
    let (server, client, breaking) = match check {
        VersionCheck::Compatible | VersionCheck::Unreachable => return true,
        VersionCheck::MinorMismatch { server, client } => (server, client, false),
        VersionCheck::MajorMismatch { server, client } => (server, client, true),
    };

    // Built on both platforms: web uses them as the give-up text once the
    // auto-update has waited long enough, at which point "please refresh"
    // is exactly the right thing to say.
    let soft = format!(
        "Server API v{server} differs from this client's v{client} (non-breaking) — {}",
        update_hint_soft()
    );
    let hard = format!(
        "This client (API v{client}) is incompatible with the server (API v{server}). {}",
        update_hint_hard()
    );

    #[cfg(target_arch = "wasm32")]
    {
        if breaking {
            // Say why the app has stopped working rather than showing a bare
            // "updating..." — the reload may be seconds away (waiting on the
            // web container to finish restarting), and an unexplained dead
            // app for that long is worse than an explained one.
            error_message.set(Some(hard));
        } else {
            info_message.set(Some(
                "A new version is available — updating shortly...".to_string(),
            ));
        }
        // On a breaking mismatch the error above already stands; only the
        // soft notice needs replacing if we end up giving up.
        watch_for_new_bundle(info_message, if breaking { None } else { Some(soft) });
        !breaking
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if breaking {
            error_message.set(Some(hard));
            false
        } else {
            info_message.set(Some(soft));
            true
        }
    }
}

/// How often a pending auto-update re-checks whether the origin has started
/// serving a different bundle, and how many times before it gives up. ~60s
/// total: comfortably longer than the gap between the server and the web
/// container being recreated during a deploy, short enough that a genuinely
/// stuck deploy surfaces as a banner instead of spinning silently forever.
#[cfg(target_arch = "wasm32")]
const BUNDLE_POLL_MS: u64 = 3000;
#[cfg(target_arch = "wasm32")]
const BUNDLE_POLL_ATTEMPTS: usize = 20;

/// The build id of the **web container** — the one serving this bundle —
/// from the `/version.txt` written into its image (see the Dockerfile).
///
/// This is the one question a running tab asks that does not go to the server,
/// and it has to be: the server can only report its own build, and during a
/// deploy the two containers are briefly on different commits. `None` if it
/// cannot be read — the web container mid-restart, or a dev build that wrote
/// no file — in which case "would reloading help?" is answered "cannot tell",
/// and the caller declines rather than guesses.
#[cfg(target_arch = "wasm32")]
async fn fetch_web_build_id() -> Option<String> {
    let response = Request::get("/version.txt").send().await.ok()?;
    if !response.ok() {
        return None;
    }
    parse_served_version(&response.text().await.ok()?)
}

/// Validates that a `/version.txt` body really is a bundle id before
/// anything compares it against ours.
///
/// A 200 response is not enough on its own. Caddy's SPA fallback
/// (`try_files {path} /index.html`) serves **index.html with status 200** for
/// any path that isn't a real file, so an origin without a `/version.txt` —
/// a `dx serve` dev build, a hand-built image — answers this probe with a
/// page of HTML rather than a 404. Taken at face value that HTML would never
/// match, so the watcher would reload, get the same fallback again, and
/// spin: precisely the loop this check exists to prevent.
///
/// The id is a git commit id (see the Dockerfile), so anything that is not
/// plain hex of a sane length is treated as "no answer". HTML fails on the
/// leading `<`, and also on its spaces and newlines.
///
/// **The lower bound is 7, not 8.** `git rev-parse --short` gives seven
/// characters and that is what a deploy stamps, so a bound of 8 would reject
/// every real id — leaving the client permanently unable to tell, silently
/// never reloading, with nothing failing to say so. That is exactly the
/// failure this whole mechanism exists to remove, so it is asserted below.
// Deliberately not `#[cfg(target_arch = "wasm32")]` like its caller: keeping
// it target-independent is what lets the tests below run under a normal
// `cargo test`, which is the only place this logic is actually exercised.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn parse_served_version(body: &str) -> Option<String> {
    let id = body.trim();
    let plausible = (7..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit());
    plausible.then(|| id.to_string())
}

/// Whether a tab that has just become visible should start watching for a new
/// bundle (4.4.1, *How a tab learns there is a new build*): the id
/// `/version.txt` gave (already through `parse_served_version`, so `None` for
/// an unreadable body or the SPA fallback's HTML) is valid and differs from the
/// one compiled into this client.
///
/// This only says a different bundle is being served. Whether reloading would
/// land on it, or on a half-deployed pair, is the watcher's call. "Cannot tell"
/// on either side is `build_differs`'s silence, never a reload.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn should_watch_after_visible(served_id: Option<&str>, ours: Option<&str>) -> bool {
    build_differs(served_id, ours)
}

/// Reload the page as soon — and only as soon — as doing so would actually
/// land on different code.
///
/// The naive version of this (reload the moment skew is detected) loops.
/// `docker compose up -d` recreates `server` before `web`, so there's a
/// window where the new server is live while this container still serves the
/// old bundle; a tab reloading into that window gets the same bundle back and
/// tries again. Worse, reloading a moment later, while `web` itself is
/// restarting, lands the tab on a browser connection-error page with no
/// client code left running to recover itself.
///
/// Comparing the served build against our own sidesteps both: an unchanged
/// or unreadable `/version.txt` means we simply wait and ask again. It also
/// naturally handles skew that a reload can't fix at all — a fresh load
/// already has the current bundle, so if the versions match we poll, give up,
/// and fall back to telling the user, which is all that was ever possible.
/// True while a watcher is running, so a header arriving on every response
/// cannot start a second one alongside the first.
#[cfg(target_arch = "wasm32")]
static WATCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_arch = "wasm32")]
fn watch_for_new_bundle(mut info_message: Signal<Option<String>>, give_up_message: Option<String>) {
    use std::sync::atomic::Ordering;
    // The header arrives on every response, so without this a busy tab would
    // start a watcher every few seconds and run them all at once.
    if WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    spawn(async move {
        // Our own build, compiled in. Without one — a dev build that set no
        // TILE_LITE_ELITE_BUILD_ID — there is nothing to compare against, and
        // "cannot tell" must never become "reload".
        let Some(ours) = CLIENT_BUILD_ID else {
            WATCHING.store(false, Ordering::SeqCst);
            if let Some(message) = give_up_message {
                info_message.set(Some(message));
            }
            return;
        };
        for _ in 0..BUNDLE_POLL_ATTEMPTS {
            if let Some(web) = fetch_web_build_id().await {
                let server = SERVER_BUILD.peek().clone();
                // The containers disagreeing means a deploy is in flight. Wait:
                // whichever of them moved first, the other is about to follow,
                // and reloading now lands this tab on a half-updated pair.
                let mid_deploy = server.as_deref().is_some_and(|server| server != web);
                if !mid_deploy && web != ours {
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().reload();
                    }
                    return;
                }
            }
            sleep_ms(BUNDLE_POLL_MS).await;
        }
        WATCHING.store(false, Ordering::SeqCst);
        if let Some(message) = give_up_message {
            info_message.set(Some(message));
        }
    });
}

/// Counts each time the page goes from hidden to visible, for as long as the
/// app runs. Registered once; the closure is leaked on purpose, since the
/// listener lives as long as the page does.
#[cfg(target_arch = "wasm32")]
fn on_page_visible(mut counter: Signal<u32>) {
    use web_sys::wasm_bindgen::{JsCast, closure::Closure};
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let watched = document.clone();
    let listener = Closure::<dyn FnMut()>::new(move || {
        // `try_write`: the listener outlives a remount of `RootApp` (dev
        // hot-reload), after which the signal it holds is gone.
        if watched.visibility_state() == web_sys::VisibilityState::Visible
            && let Ok(mut count) = counter.try_write()
        {
            *count += 1;
        }
    });
    let _ = document
        .add_event_listener_with_callback("visibilitychange", listener.as_ref().unchecked_ref());
    listener.forget();
}

/// A POST whose answer is read, with a failure as the sentence to show.
async fn post_json<T, R>(url: &str, token: Option<&str>, payload: &T) -> Result<R, String>
where
    T: serde::Serialize + ?Sized,
    R: serde::de::DeserializeOwned,
{
    post(url, token, payload)
        .await
        .map_err(|failure| failure.sentence())
}

/// For endpoints that respond `204 No Content` (nothing to deserialize):
/// `post_json::<_, ()>` would fail trying to parse an empty body as JSON.
pub(crate) async fn post_no_content<T>(
    url: &str,
    token: Option<&str>,
    payload: &T,
) -> Result<(), String>
where
    T: serde::Serialize + ?Sized,
{
    post_for_text(url, token, payload)
        .await
        .map(|_| ())
        .map_err(|failure| failure.sentence())
}

/// Text shown for a request that never got a response at all — as opposed
/// to a response the server sent back rejecting it, which keeps its own
/// specific message. This is the one signal that distinguishes "the server
/// is down/unreachable" from "you made an illegal move."
/// A refusal the caller can do something about: the server's own message, plus
/// how long to wait when it said.
///
/// `429` is the caller asking too often — their own doing, and fixable by
/// slowing down. Deliberately *not* part of `backend_is_unreachable`: the
/// service is answering perfectly well, and dropping a working session into
/// the reconnect loop over a rate limit would be the opposite of what the
/// status means.
///
/// `Retry-After` carries a number of seconds. Anything else is ignored rather
/// than guessed at — a wrong wait is worse than none, because somebody will
/// believe it.
fn refusal_message(status: u16, retry_after: Option<String>, body: String) -> String {
    if status != 429 {
        return body;
    }
    with_wait(&body, seconds(retry_after.as_deref()))
}

/// `Retry-After` as a number of seconds. Anything else is ignored rather than
/// guessed at.
fn seconds(retry_after: Option<&str>) -> Option<u64> {
    retry_after?.trim().parse().ok()
}

/// A sentence with how long to wait after it, where the server said. "In 0
/// seconds" is absurd and "in 1 seconds" is unfinished.
fn with_wait(sentence: &str, seconds: Option<u64>) -> String {
    match seconds {
        Some(0) => format!("{sentence} Try again now."),
        Some(1) => format!("{sentence} Try again in 1 second."),
        Some(seconds) => format!("{sentence} Try again in {seconds} seconds."),
        None => sentence.to_string(),
    }
}

/// The sentence to show for an error body: `detail`, then `message`, so the
/// client reads a body from either server. **A 500 also shows its reference**,
/// the request's ID the server logged the failure under, so a player can quote
/// it; no other status does, because nobody can act on one.
fn error_sentence(status: u16, body: &api::ApiError) -> String {
    let sentence = body.sentence().to_string();
    match (&body.correlation_id, status) {
        (Some(id), 500) if !id.is_empty() => format!(
            "{}; quote reference {id} if you report it.",
            sentence.trim_end_matches('.')
        ),
        _ => sentence,
    }
}

/// Why a request got no answer that can be used, for every request alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// No response, or a proxy's for a server that is not serving.
    Unreachable,
    /// A 503 of the server's own: it is up, and could not do this now.
    Busy { retry_after: Option<Duration> },
    /// A 401 on a request that carried a token: the session is over.
    SessionEnded,
    /// A 401 on a request with no token: this needs signing in.
    NotSignedIn,
    /// A 403 or a 404: what was asked about is not there for this caller, who is
    /// signed in, and a refusal never ends the session.
    NotTheirs { sentence: String },
    /// A 500: something went wrong, and how much was done first is not known.
    Broken { sentence: String },
    /// Anything else, with the sentence to show.
    Refused { sentence: String },
}

impl Failure {
    pub(crate) fn said(sentence: String) -> Self {
        Self::Refused { sentence }
    }

    pub(crate) fn busy(seconds: u64) -> Self {
        Self::Busy {
            retry_after: Some(Duration::from_secs(seconds)),
        }
    }

    /// How long to leave it before asking again, where the server was away or
    /// busy and may well answer then.
    pub(crate) fn retry_ms(&self) -> Option<u64> {
        let usual = Duration::from_secs(RECONNECT_POLL_SECS);
        let wait = match self {
            Self::Unreachable => usual,
            Self::Busy { retry_after } => retry_after.unwrap_or(usual),
            _ => return None,
        };
        Some(wait.as_millis() as u64)
    }

    pub(crate) fn sentence(&self) -> String {
        match self {
            Self::Unreachable => UNREACHABLE_MESSAGE.to_string(),
            Self::Busy { retry_after } => with_wait(
                "The server is busy, so that did not happen.",
                retry_after.map(|wait| wait.as_secs()),
            ),
            Self::SessionEnded => SESSION_INVALID_MESSAGE.to_string(),
            Self::NotSignedIn => NOT_SIGNED_IN_MESSAGE.to_string(),
            Self::NotTheirs { sentence }
            | Self::Broken { sentence }
            | Self::Refused { sentence } => sentence.clone(),
        }
    }

    /// Decides from the status what to do, as every client of the API does
    /// (docs/4.4.3 *Status codes*); the body only supplies the words, except
    /// that a 503 is the server's own only if it says so, since a proxy sends
    /// one too.
    ///
    /// Only a request that *carried* a token can be told its session died.
    /// Without one a 401 means "this needs signing in", which is ordinary on a
    /// signed-out tab.
    fn of(status: u16, carried_token: bool, retry_after: Option<String>, body: &str) -> Self {
        let body: Option<api::ApiError> = serde_json::from_str(body).ok();
        if status == 503 && body.as_ref().and_then(|body| body.reason) == Some(Reason::ServiceBusy)
        {
            return Self::Busy {
                retry_after: seconds(retry_after.as_deref()).map(Duration::from_secs),
            };
        }
        if backend_is_unreachable(status) {
            return Self::Unreachable;
        }
        if status == 401 {
            return if carried_token {
                Self::SessionEnded
            } else {
                Self::NotSignedIn
            };
        }
        let sentence = body.map_or_else(
            || format!("The server refused that (HTTP {status})."),
            |body| error_sentence(status, &body),
        );
        let sentence = refusal_message(status, retry_after, sentence);
        if matches!(status, 403 | 404) {
            Self::NotTheirs { sentence }
        } else if status == 500 {
            Self::Broken { sentence }
        } else {
            Self::said(sentence)
        }
    }
}

#[cfg(test)]
mod error_body_tests {
    use super::{Failure, error_sentence};
    use api::{ApiError, Reason};
    use std::time::Duration;

    fn new_body(status: u16, reason: Reason, detail: &str, id: &str) -> ApiError {
        ApiError {
            message: detail.to_string(),
            status,
            detail: detail.to_string(),
            reason: Some(reason),
            correlation_id: Some(id.to_string()),
            ..ApiError::default()
        }
    }

    /// T11: the client reads `detail`, then `message`, and an unknown reason.
    #[test]
    fn a_new_body_an_old_body_and_an_unknown_reason_all_read() {
        let new = new_body(403, Reason::NotGameCreator, "Only the creator can.", "ID1");
        assert_eq!(error_sentence(403, &new), "Only the creator can.");

        let old: ApiError = serde_json::from_str(r#"{"message":"Game not found"}"#).unwrap();
        assert_eq!(error_sentence(404, &old), "Game not found");

        let unknown: ApiError = serde_json::from_str(
            r#"{"detail":"A newer sentence.","message":"m","reason":"A_REASON_FROM_THE_FUTURE","status":400}"#,
        )
        .unwrap();
        assert_eq!(unknown.reason, Some(Reason::Unknown));
        assert_eq!(error_sentence(400, &unknown), "A newer sentence.");
    }

    /// Decision 2: the correlation ID is shown on a 500 and on nothing else.
    #[test]
    fn only_a_500_shows_the_reference() {
        let internal = new_body(
            500,
            Reason::Internal,
            "Something went wrong on the server. It has been logged.",
            "7F3K9QWX2M4D",
        );
        assert_eq!(
            error_sentence(500, &internal),
            "Something went wrong on the server. It has been logged; quote reference 7F3K9QWX2M4D if you report it."
        );
        let refused = new_body(
            400,
            Reason::MoveRefused,
            "QI is not in the dictionary.",
            "7F3K9QWX2M4D",
        );
        assert_eq!(
            error_sentence(400, &refused),
            "QI is not in the dictionary."
        );
        let busy = new_body(503, Reason::ServiceBusy, "Busy.", "7F3K9QWX2M4D");
        assert_eq!(error_sentence(503, &busy), "Busy.");
        // An older server's 500 has no ID to show.
        let old: ApiError = serde_json::from_str(r#"{"message":"Something went wrong."}"#).unwrap();
        assert_eq!(error_sentence(500, &old), "Something went wrong.");
    }

    /// The status decides (docs/4.4.3 *Status codes*); the body only says a 503
    /// is the server's own.
    #[test]
    fn each_status_says_what_to_do() {
        let body = |status, reason, detail: &str| {
            serde_json::to_string(&new_body(status, reason, detail, "ID")).unwrap()
        };
        let expired = body(401, Reason::SessionExpired, "Session has expired");
        let busy = body(503, Reason::ServiceBusy, "Busy.");
        let refused = body(403, Reason::NotGameCreator, "Only the creator can.");
        let said = |sentence: &str| Failure::said(sentence.to_string());
        for (name, status, carried_token, wait, body, expected) in [
            (
                "a refusal keeps the session",
                403,
                true,
                None,
                refused.as_str(),
                Failure::NotTheirs {
                    sentence: "Only the creator can.".to_string(),
                },
            ),
            (
                "a dead session",
                401,
                true,
                None,
                &expired,
                Failure::SessionEnded,
            ),
            (
                "never signed in",
                401,
                false,
                None,
                &expired,
                Failure::NotSignedIn,
            ),
            (
                "the server is busy",
                503,
                true,
                Some("2"),
                &busy,
                Failure::Busy {
                    retry_after: Some(Duration::from_secs(2)),
                },
            ),
            (
                "busy for it does not say how long",
                503,
                true,
                None,
                &busy,
                Failure::Busy { retry_after: None },
            ),
            (
                "a proxy's 503",
                503,
                true,
                None,
                "Service Unavailable",
                Failure::Unreachable,
            ),
            ("a proxy's 502", 502, true, None, "", Failure::Unreachable),
            (
                "no readable body",
                500,
                true,
                None,
                "<html>",
                Failure::Broken {
                    sentence: "The server refused that (HTTP 500).".to_string(),
                },
            ),
            (
                "what it refuses for any other reason",
                409,
                true,
                None,
                &body(409, Reason::SeatsNotFilled, "Not yet."),
                said("Not yet."),
            ),
        ] {
            assert_eq!(
                Failure::of(status, carried_token, wait.map(str::to_string), body),
                expected,
                "{name}"
            );
        }
    }
}

#[cfg(test)]
mod refusal_message_tests {
    use super::refusal_message;

    /// Everything that is not a rate limit passes through untouched — a 400 or
    /// a 404 has no wait to offer and inventing one would be a lie.
    #[test]
    fn other_statuses_are_left_alone() {
        assert_eq!(
            refusal_message(400, Some("5".into()), "Bad request".into()),
            "Bad request"
        );
        assert_eq!(refusal_message(404, None, "Not found".into()), "Not found");
    }

    /// The whole point: a caller told to slow down is told for how long.
    #[test]
    fn a_rate_limit_says_how_long_to_wait() {
        assert_eq!(
            refusal_message(429, Some("30".into()), "You are asking too often.".into()),
            "You are asking too often. Try again in 30 seconds."
        );
    }

    /// The plural agrees with the number: 0 seconds, 1 second, 2 seconds. "In
    /// 1 seconds" makes an interface look unfinished, and "in 0 seconds" is
    /// absurd — a wait of none is not a wait, so it is said as one.
    #[test]
    fn the_wait_agrees_with_its_number() {
        assert_eq!(
            refusal_message(429, Some("1".into()), "Slow down.".into()),
            "Slow down. Try again in 1 second."
        );
        assert_eq!(
            refusal_message(429, Some("2".into()), "Slow down.".into()),
            "Slow down. Try again in 2 seconds."
        );
        assert_eq!(
            refusal_message(429, Some("0".into()), "Slow down.".into()),
            "Slow down. Try again now."
        );
    }

    /// `Retry-After` may also be an HTTP date, and a proxy may mangle it. A
    /// wait we cannot read is left out rather than guessed — a wrong number is
    /// worse than no number, because somebody will believe it.
    #[test]
    fn an_unreadable_wait_is_omitted_not_invented() {
        for value in [
            None,
            Some("Wed, 21 Oct 2026 07:28:00 GMT"),
            Some(""),
            Some("soon"),
        ] {
            assert_eq!(
                refusal_message(429, value.map(str::to_string), "Slow down.".into()),
                "Slow down.",
                "value: {value:?}"
            );
        }
    }

    /// Whitespace around the number is a proxy's doing, not the caller's.
    #[test]
    fn surrounding_whitespace_does_not_lose_the_wait() {
        assert_eq!(
            refusal_message(429, Some("  12  ".into()), "Slow down.".into()),
            "Slow down. Try again in 12 seconds."
        );
    }
}

const UNREACHABLE_MESSAGE: &str = "Can't reach the server.";

/// Marks the backend unreachable. Called only at the point where a request
/// never got a response — a genuine connection failure, not an HTTP error
/// status. Returns `UNREACHABLE_MESSAGE` for convenience at call sites.
/// Whether an HTTP status means the service cannot process requests right
/// now, as opposed to having processed this one and rejected it.
///
/// The useful line is not *who emitted the response* but *what the client
/// should do about it*. 502, 503 and 504 all mean "not serving requests" —
/// back off and retry — whoever produced them. 503 in particular is
/// unambiguous even from the app itself: it says the service is
/// unavailable, and retrying is exactly the right response.
///
/// A 500 is the other case: the service is up and answered, this one
/// request failed. Dropping a working session into the reconnect loop over
/// that would be worse than the bug this fixes.
///
/// What made this necessary: `web` (Caddy) and `server` are separate
/// containers, so a deploy stops the server while Caddy carries on
/// answering, and the client gets a real HTTP response carrying 502.
/// Counting that as "the server is talking to us" left a tab open across a
/// deploy stuck on the error forever — `IS_ONLINE` stayed true, and the
/// reconnect loop only runs while it is false.
fn backend_is_unreachable(status: u16) -> bool {
    (502..=504).contains(&status)
}

/// Does the game currently open have chat nobody has read yet?
///
/// One signal for both indicators — the rack panel's and the chat panel's —
/// rather than each computing it. Two derivations of one fact is how a seat's
/// invitation status came to be right in one place and wrong in the other
/// (#71), and these two sit on screen together where disagreeing would be
/// obvious.
pub static HAS_UNREAD_CHAT: GlobalSignal<bool> = Signal::global(|| false);

/// Which game the indicator is pointing at, so clicking it can go there.
pub static UNREAD_GAME_ID: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Scroll the chat into view as soon as there is a chat to scroll to.
///
/// Set when the destination is a game that is not open yet: selecting it is
/// asynchronous, and the panel does not exist at the moment of the click. The
/// ticker below retries until it does, which is simpler than threading a
/// callback through the load.
pub static SCROLL_CHAT_PENDING: GlobalSignal<bool> = Signal::global(|| false);

/// Is the unread message in the game currently open, rather than another one?
///
/// Drives which colour the indicator wears: gold for "here", clay for
/// "elsewhere", matching the mail icon on the game row it refers to. Only
/// meaningful while `HAS_UNREAD_CHAT` is true.
pub static UNREAD_IS_THIS_GAME: GlobalSignal<bool> = Signal::global(|| false);

/// Total time the chat has been visible, which is what messages age against.
/// Published so the panel can render each message's own progress without
/// owning a second clock.
pub static CHAT_VISIBLE_MS: GlobalSignal<i64> = Signal::global(|| 0);

/// The reading of `CHAT_VISIBLE_MS` when each message arrived, by message id.
/// A message's elapsed time is the difference between the two, which is what
/// drives both its highlight and how far through its fade it should be — so a
/// rebuilt element resumes rather than starting again.
pub static CHAT_MESSAGE_ARRIVED_AT: GlobalSignal<HashMap<String, i64>> =
    Signal::global(HashMap::new);

/// Wall-clock milliseconds, from whichever clock the target has.
///
/// Only ever used as a difference between two readings, so the epoch does not
/// matter — and `SeenClock` refuses to bank a negative interval, which is the
/// guard against this jumping backwards.
fn now_millis() -> i64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as i64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

/// The desktop client has no scrolled-past-the-bottom problem and no document
/// to ask, so an open game counts as visible. The ten-second rule still
/// applies, which is the part that matters: a message is read once somebody has
/// had it in front of them, not the moment it lands.
#[cfg(not(target_arch = "wasm32"))]
fn chat_messages_are_visible() -> bool {
    true
}

/// Is a game unread: has somebody else's message arrived since the watermark?
///
/// The one rule, so the rack indicator and every games-list row give the same
/// answer for the same game. Only the *input* differs — live messages for the
/// game that is open, the polled summary for the rest.
pub fn unread_for(last_received_at: Option<i64>, watermark: Option<i64>) -> bool {
    last_received_at.is_some_and(|received| watermark.is_none_or(|seen| received > seen))
}

/// Is there a chat panel on the page yet? The pending-scroll retry needs to
/// know, since a freshly selected game renders a moment after it loads.
#[cfg(not(target_arch = "wasm32"))]
pub fn chat_panel_exists() -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
pub fn chat_panel_exists() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".chat-messages").ok().flatten())
        .is_some()
}

/// Bring the chat into view — what the unread indicator beside the rack does
/// when clicked.
///
/// The indicator sits by the rack because that is where the eye is during a
/// game, but the panel it refers to can be a long way down the page on a phone.
/// Telling somebody there is a message and leaving them to find it is half a
/// feature.
///
/// Scrolling the panel into view also *is* the fix for the message being
/// unread: `chat_messages_are_visible` starts returning true, the seen clock
/// starts counting, and the mark clears on its own.
#[cfg(not(target_arch = "wasm32"))]
pub fn scroll_chat_into_view() {}

#[cfg(target_arch = "wasm32")]
pub fn scroll_chat_into_view() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(document) = window.document() else {
        return;
    };
    if let Ok(Some(panel)) = document.query_selector(".chat-messages") {
        panel.scroll_into_view();
    }
}

/// Are the chat messages somewhere a person could actually see them?
///
/// Two conditions, because either alone is wrong. `document.hidden` catches the
/// background tab, which no amount of scroll position would reveal. The panel's
/// own rectangle catches the case the phone makes ordinary: the tab is in front
/// of you and the chat is scrolled past the bottom of the screen.
///
/// Absent panel — no game open, or the element not yet rendered — is "not
/// visible", which is the safe answer: it leaves the message marked unread
/// rather than clearing something nobody saw.
#[cfg(target_arch = "wasm32")]
fn chat_messages_are_visible() -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    let Some(document) = window.document() else {
        return false;
    };
    if document.hidden() {
        return false;
    }
    let Ok(Some(panel)) = document.query_selector(".chat-messages") else {
        return false;
    };
    let rect = panel.get_bounding_client_rect();
    let viewport_height = window
        .inner_height()
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    // Any part of it on screen counts. Requiring the whole panel would mean a
    // tall conversation never counted as visible at all.
    rect.bottom() > 0.0 && rect.top() < viewport_height && rect.height() > 0.0
}

/// Whether the chat messages are somewhere a person could actually see them:
/// the tab in the foreground, and the panel on screen rather than scrolled past.
///
/// Read by the message fade, which pauses when this is false, and by the seen
/// clock, which stops accumulating. One signal so the two cannot disagree about
/// what "visible" means — the fade somebody watches finishing has to be the
/// same thing that marks the message read.
pub static CHAT_IS_VISIBLE: GlobalSignal<bool> = Signal::global(|| false);

/// The build this client was compiled from, matching what the server stamps on
/// every response. `None` on a build with no id, where the comparison below
/// cannot be made and correctly is not.
// Only the browser reloads, so only the wasm build reads this. Kept
// target-independent rather than cfg'd out, so the comparison below can be
// tested under a plain `cargo test` — which is the only place it is exercised
// at all.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const CLIENT_BUILD_ID: Option<&str> = option_env!("TILE_LITE_ELITE_BUILD_ID");

/// The build the server said it was running, on the most recent response.
///
/// Kept rather than reduced to a flag, because the *value* is half of the
/// deploy-window test: the web container and the server disagreeing is what
/// tells a tab an upgrade is in flight and it should wait rather than reload.
///
/// The reload is not decided here. A request helper has no signals to explain
/// itself with, and this header describes the **server** while the bundle comes
/// from a different container — so on its own it can say that something moved,
/// never that new code is ready for this tab.
static SERVER_BUILD: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Records that the server is running a build this client is not.
///
/// Two silences, both deliberate. A server with no build id sets no header, and
/// a client with no build id cannot compare — in either case we cannot tell new
/// code from old, and the honest response is to do nothing rather than guess.
fn note_server_build(served: Option<&str>) {
    let Some(served) = served else {
        return;
    };
    if SERVER_BUILD.peek().as_deref() == Some(served) {
        return;
    }
    *SERVER_BUILD.write() = Some(served.to_string());
}

/// Split from `note_server_build` so it can be tested: `CLIENT_BUILD_ID` is
/// fixed at compile time and unset under `cargo test`, so a test going through
/// it could only ever see the "cannot tell" case.
///
/// Answers **only** the question "do I know these are different". Both unknowns
/// are `false`, which is what makes the caller's silence the right silence: not
/// knowing must never be treated as a change, or an unidentified build would
/// reload on every response forever.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn build_differs(served: Option<&str>, ours: Option<&str>) -> bool {
    match (served, ours) {
        (Some(served), Some(ours)) => !served.is_empty() && !ours.is_empty() && served != ours,
        _ => false,
    }
}

pub(crate) fn mark_offline() -> String {
    *IS_ONLINE.write() = false;
    UNREACHABLE_MESSAGE.to_string()
}

/// Marks the backend reachable — called as soon as any HTTP response
/// arrives at all, even a rejection, since that still proves the server is
/// up and talking to us.
pub(crate) fn mark_online() {
    if !*IS_ONLINE.read() {
        *IS_ONLINE.write() = true;
    }
}

/// Caps how long a single attempt inside `with_network_retry` can take. A
/// dropped-then-suspended mobile request (backgrounded tab) can otherwise
/// sit forever without either resolving or rejecting, which would leave
/// `is_submitting` stuck `true` — and the submit button disabled — with no
/// error ever arriving to trigger a retry.
const NETWORK_ATTEMPT_TIMEOUT_MS: u64 = 8_000;

async fn with_attempt_timeout<T>(
    fut: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    use futures_util::future::{Either, select};
    futures_util::pin_mut!(fut);
    let timeout = sleep_ms(NETWORK_ATTEMPT_TIMEOUT_MS);
    futures_util::pin_mut!(timeout);
    match select(fut, timeout).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err(mark_offline()),
    }
}

/// Retries `attempt` a few times, but only while it keeps failing with
/// `UNREACHABLE_MESSAGE` — a single dropped request (a mobile network blip
/// mid-flight) shouldn't leave the caller stuck with nothing to do but
/// notice a small error message and retry by hand. A genuine rejection
/// (wrong password, taken email, ...) comes back as a different message and
/// is returned immediately, since trying again can't change that outcome.
/// Each attempt is individually time-capped (see `with_attempt_timeout`) so
/// a hung request can't keep this — and the caller's "submitting" state —
/// stuck indefinitely. `retry_message` is set to a user-visible status
/// between attempts and always cleared before returning, so the caller
/// doesn't need its own bookkeeping to know when retrying has stopped.
async fn with_network_retry<T, F, Fut>(
    mut retry_message: Signal<Option<String>>,
    mut attempt: F,
) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    retry_message.set(None);
    let mut result = with_attempt_timeout(attempt()).await;
    for attempt_number in 1..=NETWORK_RETRY_ATTEMPTS {
        if !matches!(&result, Err(error) if error == UNREACHABLE_MESSAGE) {
            break;
        }
        retry_message.set(Some(format!(
            "Having trouble reaching the server — retrying ({attempt_number}/{NETWORK_RETRY_ATTEMPTS})…"
        )));
        sleep_ms(NETWORK_RETRY_DELAY_MS).await;
        result = with_attempt_timeout(attempt()).await;
    }
    retry_message.set(None);
    result
}

async fn get_json<R>(url: &str) -> Result<R, String>
where
    R: serde::de::DeserializeOwned,
{
    get_json_auth(url, None).await
}

/// A GET, with a failure as the sentence to show.
async fn get_json_auth<R>(url: &str, token: Option<&str>) -> Result<R, String>
where
    R: serde::de::DeserializeOwned,
{
    get(url, token).await.map_err(|failure| failure.sentence())
}

pub(crate) async fn get<R>(url: &str, token: Option<&str>) -> Result<R, Failure>
where
    R: serde::de::DeserializeOwned,
{
    parsed(&request(url, token, None).await?)
}

pub(crate) async fn post<T, R>(url: &str, token: Option<&str>, payload: &T) -> Result<R, Failure>
where
    T: serde::Serialize + ?Sized,
    R: serde::de::DeserializeOwned,
{
    parsed(&post_for_text(url, token, payload).await?)
}

pub(crate) async fn post_for_text<T>(
    url: &str,
    token: Option<&str>,
    payload: &T,
) -> Result<String, Failure>
where
    T: serde::Serialize + ?Sized,
{
    let body = serde_json::to_string(payload).map_err(|error| Failure::said(error.to_string()))?;
    request(url, token, Some(body)).await
}

fn parsed<R: serde::de::DeserializeOwned>(text: &str) -> Result<R, Failure> {
    serde_json::from_str(text).map_err(|error| Failure::said(error.to_string()))
}

/// One request, a POST where there is a body and a GET where there is none,
/// and what every response does whatever it was for: it settles whether the
/// server is reachable, notes the server's build and says when the session has
/// ended.
///
/// The build is read on every response, not only a refusal: a tab whose
/// requests all succeed has to learn of a new bundle too (#67).
async fn request(url: &str, token: Option<&str>, body: Option<String>) -> Result<String, Failure> {
    let answer = send(url, token, body).await.inspect_err(|failure| {
        if *failure == Failure::Unreachable {
            mark_offline();
        }
    })?;
    note_server_build(answer.build_id.as_deref());
    if (200..300).contains(&answer.status) {
        mark_online();
        return Ok(answer.body);
    }
    let failure = Failure::of(
        answer.status,
        token.is_some(),
        answer.retry_after,
        &answer.body,
    );
    if failure == Failure::Unreachable {
        mark_offline();
    } else {
        mark_online();
    }
    if failure == Failure::SessionEnded {
        *SESSION_INVALID.write() = true;
    }
    Err(failure)
}

/// A response, as both HTTP clients give it: `reqwest` on the desktop and
/// `gloo` in the browser share no type.
struct Answer {
    status: u16,
    retry_after: Option<String>,
    build_id: Option<String>,
    body: String,
}

#[cfg(not(target_arch = "wasm32"))]
async fn send(url: &str, token: Option<&str>, body: Option<String>) -> Result<Answer, Failure> {
    let http = reqwest::Client::new();
    let mut request = match body {
        Some(body) => http
            .post(url)
            .header("Content-Type", "application/json")
            .body(body),
        None => http.get(url),
    };
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.map_err(|_| Failure::Unreachable)?;
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    Ok(Answer {
        status: response.status().as_u16(),
        retry_after: header("retry-after"),
        build_id: header("x-build-id"),
        body: response.text().await.map_err(|_| Failure::Unreachable)?,
    })
}

#[cfg(target_arch = "wasm32")]
async fn send(url: &str, token: Option<&str>, body: Option<String>) -> Result<Answer, Failure> {
    let mut builder = if body.is_some() {
        Request::post(url).header("Content-Type", "application/json")
    } else {
        Request::get(url)
    };
    if let Some(token) = token {
        builder = builder.header("Authorization", &format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => builder.body(body),
        None => builder.build(),
    }
    .map_err(|error| Failure::said(error.to_string()))?;
    let response = request.send().await.map_err(|_| Failure::Unreachable)?;
    Ok(Answer {
        status: response.status(),
        retry_after: response.headers().get("retry-after"),
        build_id: response.headers().get("x-build-id"),
        body: response.text().await.map_err(|_| Failure::Unreachable)?,
    })
}

/// The dictionary the live move preview validates against, for the given
/// `VariantRules.language` (e.g. "sowpods", "enable2k"). Native builds
/// (server and desktop) already have every known dictionary compiled in —
/// nothing to fetch. The wasm/web build deliberately doesn't embed any of
/// them (see `rules_shared::dictionary`'s doc comments), so this is a real
/// network round-trip there, resolving to `None` if it fails or the
/// language is unrecognized (the preview just stays absent, same as while
/// nothing's staged yet — never a hard error).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn load_client_dictionary(
    _server_url: &str,
    language: &str,
    _token: Option<String>,
) -> Option<&'static rules_shared::TieredDictionary> {
    rules_shared::dictionary_by_name(language)
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn load_client_dictionary(
    server_url: &str,
    language: &str,
    token: Option<String>,
) -> Option<&'static rules_shared::TieredDictionary> {
    let text = request(
        &format!("{server_url}/dictionaries/{language}"),
        token.as_deref(),
        None,
    )
    .await
    .ok()?;
    // The fetched text is dropped once the structure is built — it copies
    // what it needs into its own arena. The previous implementation leaked
    // the whole ~2.7MB string as well, which mattered on a page load.
    let alphabet = rules_shared::alphabet_by_name(language)?;
    Some(Box::leak(Box::new(
        rules_shared::TieredDictionary::from_word_list(&text, &alphabet),
    )))
}

/// `token` travels as a query parameter, not the `Authorization` header
/// every other request uses — browsers' native `WebSocket` API can't set
/// custom headers on the handshake. Session tokens are plain UUIDs (hex
/// digits and hyphens only), so no percent-encoding is needed here.
pub(crate) fn websocket_url(
    server_url: &str,
    game_id: &str,
    token: Option<&str>,
) -> Result<String, String> {
    if let Some(url) = server_url.strip_prefix("http://") {
        return Ok(with_token_query(
            format!("ws://{url}/games/{game_id}/events"),
            token,
        ));
    }
    if let Some(url) = server_url.strip_prefix("https://") {
        return Ok(with_token_query(
            format!("wss://{url}/games/{game_id}/events"),
            token,
        ));
    }
    // An empty `server_url` means "same origin as the page" (see
    // `default_server_url` — used when a reverse proxy serves both the
    // static assets and the API from one host, e.g. the container
    // deployment). There's no explicit scheme/host to rewrite in that case,
    // so it's derived from the browser's own location instead.
    if server_url.is_empty() {
        return same_origin_websocket_url(game_id, token);
    }
    Err(format!("Unsupported server url: {server_url}"))
}

fn with_token_query(url: String, token: Option<&str>) -> String {
    match token {
        Some(token) => format!("{url}?token={token}"),
        None => url,
    }
}

/// The app has no router (see `crates/ui/src/views/reset_password.rs`'s doc
/// comment for why) — this is the one place a URL path/query is read to
/// decide what to render. Only meaningful on web: a password-reset link is
/// always clicked from an email client into a browser, never opened by the
/// desktop build, which has no URL bar to land a deep link on.
#[cfg(target_arch = "wasm32")]
fn reset_password_token_from_url() -> Option<String> {
    let location = web_sys::window()?.location();
    if location.pathname().ok()?.trim_end_matches('/') != "/reset-password" {
        return None;
    }
    let search = location.search().ok()?;
    // Tokens are plain UUIDs (hex digits and hyphens only), so there's
    // nothing here that could need percent-decoding — a plain split is
    // enough without pulling in a URL-encoding crate for this one call site.
    search.strip_prefix('?')?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "token" && !value.is_empty()).then(|| value.to_string())
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn reset_password_token_from_url() -> Option<String> {
    None
}

/// Same pattern as `reset_password_token_from_url` — an emailed
/// `SeatClaim::Email` join link (`/invite?id=...`) is the other place this
/// app reads a URL, always clicked from an email client, never opened by
/// the desktop build.
#[cfg(target_arch = "wasm32")]
pub(crate) fn invite_id_from_url() -> Option<String> {
    let location = web_sys::window()?.location();
    if location.pathname().ok()?.trim_end_matches('/') != "/invite" {
        return None;
    }
    let search = location.search().ok()?;
    search.strip_prefix('?')?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "id" && !value.is_empty()).then(|| value.to_string())
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn invite_id_from_url() -> Option<String> {
    None
}

/// Clears `/invite?id=...` back to `/` once the invitation's been handled
/// (accepted or dismissed) — so reloading or navigating back doesn't
/// re-trigger the confirmation flow for an invitation that's already been
/// dealt with. A no-op if the app never had a URL to read from in the first
/// place (native, or web with nothing to strip).
#[cfg(target_arch = "wasm32")]
pub(crate) fn strip_invite_from_url() {
    if let Some(history) = web_sys::window().and_then(|window| window.history().ok()) {
        let _ =
            history.replace_state_with_url(&web_sys::wasm_bindgen::JsValue::NULL, "", Some("/"));
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn strip_invite_from_url() {}

#[cfg(target_arch = "wasm32")]
fn same_origin_websocket_url(game_id: &str, token: Option<&str>) -> Result<String, String> {
    let location = web_sys::window()
        .ok_or_else(|| "No browser window available".to_string())?
        .location();
    let protocol = location
        .protocol()
        .map_err(|_| "Could not read page protocol".to_string())?;
    let host = location
        .host()
        .map_err(|_| "Could not read page host".to_string())?;
    let ws_scheme = if protocol == "https:" { "wss" } else { "ws" };
    Ok(with_token_query(
        format!("{ws_scheme}://{host}/games/{game_id}/events"),
        token,
    ))
}

/// The desktop build never runs with a same-origin (empty) `server_url` — it
/// always talks to an explicit configured server — so this is unreachable
/// in practice; it exists only so `websocket_url` compiles for both targets.
#[cfg(not(target_arch = "wasm32"))]
fn same_origin_websocket_url(_game_id: &str, _token: Option<&str>) -> Result<String, String> {
    Err("Same-origin server URLs are only supported on the web build".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A different build on the server is what triggers the update check. This
    /// is the whole of that decision, and the interesting half is when it says
    /// **no**.
    ///
    /// A tab that had been idle across a deploy used to never notice at all:
    /// the check hung off offline-recovery, so it needed the client to have
    /// lost the server and got it back. A tab holding no connection never does.
    #[test]
    fn a_different_server_build_is_noticed() {
        assert!(
            build_differs(Some("b2d4e10"), Some("a1c9f02")),
            "a server running different code is the case this exists for"
        );
        assert!(
            !build_differs(Some("a1c9f02"), Some("a1c9f02")),
            "the same build is not a reason to reload"
        );
    }

    /// Not knowing is never a change.
    ///
    /// A server with no build id sets no header; a client with no build id has
    /// nothing to compare. Either way the honest answer is "cannot tell", and
    /// it must not be reported as a difference — a build that answered "yes" to
    /// an unknown would reload on every response, forever, which is a worse
    /// failure than the staleness this fixes.
    #[test]
    fn an_unknown_build_is_never_treated_as_a_change() {
        assert!(!build_differs(None, Some("a1c9f02")), "server said nothing");
        assert!(!build_differs(Some("a1c9f02"), None), "we have no id");
        assert!(!build_differs(None, None), "neither end knows");
        assert!(
            !build_differs(Some(""), Some("a1c9f02")),
            "empty is not an id"
        );
        assert!(!build_differs(Some("a1c9f02"), Some("")), "nor is ours");
    }

    /// A tab left open across a deploy used to stick on `HTTP 502` and never
    /// retry. `web` (Caddy) and `server` are separate containers, so while
    /// the server restarts Caddy answers with 502 — a real response, which
    /// the client counted as proof the server was up. `IS_ONLINE` stayed
    /// true, and the reconnect loop only runs while it is false.
    #[test]
    fn the_gateway_family_means_the_server_is_down_not_the_request_wrong() {
        for status in [502, 503, 504] {
            assert!(
                backend_is_unreachable(status),
                "{status} is the proxy saying it cannot reach the app server, \
                 so the client should go offline and start retrying"
            );
        }
    }

    /// The other side of the line, which matters just as much: these come
    /// *from* the server, so it is up. Treating them as unreachable would
    /// drop a working session into the reconnect loop over one bad request.
    #[test]
    fn other_failures_do_not_mean_the_server_is_down() {
        for status in [200, 400, 401, 403, 404, 409, 422, 500] {
            assert!(
                !backend_is_unreachable(status),
                "{status} is the server itself answering — it is reachable"
            );
        }
    }

    #[test]
    fn served_version_accepts_a_bundle_hash() {
        assert_eq!(
            parse_served_version("a1b2c3d4e5f60789"),
            Some("a1b2c3d4e5f60789".to_string())
        );
    }

    #[test]
    fn served_version_trims_whitespace() {
        assert_eq!(
            parse_served_version("  a1b2c3d4e5f60789\n"),
            Some("a1b2c3d4e5f60789".to_string())
        );
    }

    /// The id identifies the bundle by content, so a release version is no
    /// longer what lives here — and must not be accepted, or a tab that
    /// somehow met an old-format file would treat it as a real id and
    /// reload against unchanged code.
    #[test]
    fn served_version_rejects_the_old_release_version_format() {
        assert_eq!(parse_served_version("0.4.10"), None);
        assert_eq!(parse_served_version("0.4.10+a1c9f02"), None);
    }

    /// The one that matters: Caddy's SPA fallback answers a missing
    /// /version.txt with index.html and a 200, and treating that as a
    /// version would put the update watcher into a reload loop.
    #[test]
    fn served_version_rejects_an_html_spa_fallback() {
        assert_eq!(
            parse_served_version("<!DOCTYPE html>\n<html><head><title>Tile Lite Elite</title>"),
            None
        );
    }

    /// What the visibility listener does with a `/version.txt` body: the body
    /// goes through `parse_served_version` and the result against our own id.
    fn watches_for(body: Option<&str>, ours: Option<&str>) -> bool {
        let served = body.and_then(parse_served_version);
        should_watch_after_visible(served.as_deref(), ours)
    }

    #[test]
    fn becoming_visible_watches_when_a_different_valid_id_is_served() {
        assert!(watches_for(Some("b2c3d4e\n"), Some("a1b2c3d")));
    }

    #[test]
    fn becoming_visible_does_not_watch_when_the_same_id_is_served() {
        assert!(!watches_for(Some("a1b2c3d\n"), Some("a1b2c3d")));
    }

    #[test]
    fn becoming_visible_does_not_watch_when_the_body_could_not_be_read() {
        assert!(!watches_for(None, Some("a1b2c3d")));
        assert!(!watches_for(Some(""), Some("a1b2c3d")));
    }

    /// Caddy's SPA fallback answers a missing /version.txt with HTML and a 200;
    /// that differs from every id and must still not start a watcher.
    #[test]
    fn becoming_visible_does_not_watch_on_the_spa_fallbacks_html() {
        assert!(!watches_for(
            Some("<!DOCTYPE html>\n<html><head><title>Tile Lite Elite</title>"),
            Some("a1b2c3d")
        ));
    }

    #[test]
    fn becoming_visible_does_not_watch_with_no_compiled_in_id() {
        assert!(!watches_for(Some("b2c3d4e"), None));
        assert!(!watches_for(Some("b2c3d4e"), Some("")));
    }

    /// U14.
    #[test]
    fn the_top_line_names_the_version_under_test_and_then_both_halves() {
        let health = |test_version: Option<&str>| api::HealthDto {
            status: "ok".to_string(),
            api_version: api::ApiVersion {
                major: 2,
                minor: 17,
            },
            app_version: "0.11.0+abc1234".to_string(),
            schema_version: Some(1),
            test_version: test_version.map(str::to_string),
        };
        let client = format!("client app 1.2.3 · api {}", api::API_VERSION);
        let server = "server app 0.11.0+abc1234 · api 2.17";
        let line = |health: Option<&api::HealthDto>, is_development| {
            super::version_line("1.2.3", health, is_development)
        };
        for is_development in [false, true] {
            assert_eq!(
                line(Some(&health(Some("#71 WP B-3"))), is_development),
                format!("#71 WP B-3 · {client} · {server}")
            );
            // Before `/health` has answered.
            assert_eq!(line(None, is_development), client);
        }
        assert_eq!(line(Some(&health(None)), false), client);
        assert_eq!(
            line(Some(&health(None)), true),
            format!("{client} · {server}")
        );
    }

    #[test]
    fn served_version_rejects_empty_or_whitespace_only_bodies() {
        assert_eq!(parse_served_version(""), None);
        assert_eq!(parse_served_version("   \n  "), None);
    }

    #[test]
    fn served_version_rejects_anything_that_is_not_plain_hex() {
        assert_eq!(parse_served_version("v0.4.10"), None);
        assert_eq!(parse_served_version("not a version"), None);
        // Hex-ish but with separators, which the hash never has.
        assert_eq!(parse_served_version("a1b2-c3d4-e5f6"), None);
    }

    #[test]
    fn served_version_rejects_implausible_lengths() {
        assert_eq!(parse_served_version(&"a".repeat(65)), None);
        // Too short to be a digest — likelier a truncated read than an id.
        assert_eq!(parse_served_version("abc"), None);
    }

    /// The length actually produced by the Dockerfile, so the two cannot
    /// drift into disagreeing about what a valid id looks like.
    ///
    /// **Seven characters is the real case.** `version.txt` holds the build id
    /// — a `git rev-parse --short` commit id — and every one this project has
    /// ever deployed is seven. The bound used to start at 8, from when the file
    /// held a 16-character digest, and leaving it there while changing what the
    /// file contains would have rejected every genuine id: the client would
    /// read "cannot tell" forever, decline to reload forever, and report
    /// nothing. A silent no-op is the failure this mechanism exists to remove,
    /// so it is pinned here rather than left to be noticed in production.
    #[test]
    fn served_version_accepts_the_length_the_build_writes() {
        for id in ["3d821e9", "8a5d71d", "b717733"] {
            assert_eq!(
                parse_served_version(id),
                Some(id.to_string()),
                "{id} is a real deployed build id and must be readable"
            );
        }
        // The previous format, still valid: nothing needs it, but a bound that
        // rejected it would mean the check had drifted the other way.
        assert!(parse_served_version("0123456789abcdef").is_some());
    }

    #[test]
    fn websocket_url_rewrites_http_and_https_schemes() {
        assert_eq!(
            websocket_url("http://example.com:3000", "game-1", None),
            Ok("ws://example.com:3000/games/game-1/events".to_string())
        );
        assert_eq!(
            websocket_url("https://example.com", "game-1", None),
            Ok("wss://example.com/games/game-1/events".to_string())
        );
    }

    #[test]
    fn websocket_url_appends_a_token_query_parameter_when_present() {
        assert_eq!(
            websocket_url("http://example.com:3000", "game-1", Some("tok-123")),
            Ok("ws://example.com:3000/games/game-1/events?token=tok-123".to_string())
        );
    }

    #[test]
    fn websocket_url_rejects_an_unrecognized_scheme() {
        assert!(websocket_url("ftp://example.com", "game-1", None).is_err());
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn websocket_url_same_origin_is_only_supported_on_web() {
        // The desktop/native build never actually passes an empty
        // server_url (it always talks to an explicit configured server),
        // so this just confirms the fallback doesn't panic — same-origin
        // resolution itself is only meaningful in a browser.
        assert!(websocket_url("", "game-1", None).is_err());
    }

    #[test]
    fn matching_version_is_compatible() {
        let v = api::ApiVersion { major: 1, minor: 2 };
        assert_eq!(compare_api_version(v, v), VersionCheck::Compatible);
    }

    #[test]
    fn differing_major_is_a_hard_mismatch() {
        let server = api::ApiVersion { major: 2, minor: 0 };
        let client = api::ApiVersion { major: 1, minor: 0 };
        assert_eq!(
            compare_api_version(server, client),
            VersionCheck::MajorMismatch { server, client }
        );
    }

    #[test]
    fn differing_minor_with_matching_major_is_a_soft_mismatch() {
        let server = api::ApiVersion { major: 1, minor: 3 };
        let client = api::ApiVersion { major: 1, minor: 1 };
        assert_eq!(
            compare_api_version(server, client),
            VersionCheck::MinorMismatch { server, client }
        );
    }
}
