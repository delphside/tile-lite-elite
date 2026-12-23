// Outside tests no code in server-game's library or binary may use `unsafe`: it
// could transmute a game's guard or handle back into the lock under it
// (app/game_service/handle.rs).
#![cfg_attr(not(test), forbid(unsafe_code))]

use std::net::SocketAddr;

use server_game::email::EmailConfig;
use server_game::{AppState, SupportMailConfig, app_version, build_router, spawn_scheduler};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // RUST_LOG controls verbosity (e.g. `RUST_LOG=debug`, or
    // `RUST_LOG=server_game=debug,tower_http=debug` to scope it) — defaults
    // to `info` for this crate and `warn` for everything else so a plain
    // `docker compose logs` / journal isn't dominated by dependency noise.
    //
    // **JSON, one object per line** (#174). The owner's requirement was that a
    // log can be *deserialised* — counted, grouped, filtered — rather than
    // read with `grep` and hope. The human-readable rendering is not lost, it
    // moves: `journalctl -o cat | jq -r '...'` renders it at reading time,
    // which is the right moment, because a stored line has to serve every
    // future question and a rendered one serves the question being asked now.
    //
    // `docs/4.4.7-log-events.md` lists the events and their fields, and its
    // schema declares those of the account, email and admin routes. CI's *Log
    // hygiene* step (`check-log-hygiene.py`) compares the test suite's log with
    // it. A field added to a declared event without adding it there fails CI,
    // which keeps "identifiers only" a property rather than an intention.
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "server_game=info,tower_http=info,warn".into()),
        )
        .init();

    let database_url = std::env::var("TILE_LITE_ELITE_DATABASE_URL")
        .unwrap_or_else(|_| "sqlite://data/tile-lite-elite.sqlite3".to_string());
    let bind =
        std::env::var("TILE_LITE_ELITE_BIND").unwrap_or_else(|_| "127.0.0.1:3000".to_string());
    // Only used to build the link inside a password-reset email — see
    // `AppState::public_base_url`'s doc comment. Defaults to the local web
    // dev server so the flow works out of the box in dev without this var
    // set; production sets it explicitly (docker-compose.yml).
    let public_base_url = std::env::var("TILE_LITE_ELITE_PUBLIC_BASE_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
    // Unset in local dev by default — every email-triggering flow still
    // works without it, just logging the message instead of sending it
    // (see EmailConfig's doc comment). Production sets both explicitly.
    let email_api_key = std::env::var("RESEND_API_KEY")
        .ok()
        .filter(|key| !key.is_empty());
    let email_from_address = std::env::var("RESEND_FROM_ADDRESS")
        .unwrap_or_else(|_| "Tile Lite Elite <noreply@mail.tileliteelite.com>".to_string());
    let reply_to = server_game::email::reply_to_from_setting(
        std::env::var("SUPPORT_REPLY_TO").ok().as_deref(),
    );
    let email_config = EmailConfig::new(email_api_key, email_from_address).with_reply_to(reply_to);
    // Both keys or no poller: `SupportMailConfig::new` is `None` unless both
    // are set and non-empty, and the job is then not registered at all.
    let support_mail = SupportMailConfig::new(
        std::env::var("SUPPORT_POLL_RESEND_API_KEY").ok(),
        std::env::var("SUPPORT_POLL_GITHUB_TOKEN").ok(),
    );

    // `--list-bot-names`: the pre-flight read of production before the 1.0.0
    // deploy, tab-separated, and exit. One line for each account whose name is
    // a bot's or looks like one (`persistence::is_bot_display_name`):
    // `id`, display name, `person` or `bot`. Then one line for each group of
    // accounts whose names fold to one (they would stop the start-up rebuild):
    // `collision`, the ids; and one for each person's name that breaks the
    // rules a name is now set by (informational, as stored names are
    // grandfathered): `rule`, id, display name, the rule. A read only: the
    // database is opened read-only and not migrated (4.4.2's 0009 row; the
    // release runbook is #268's `## Runbook`).
    if std::env::args().any(|arg| arg == "--list-bot-names") {
        let report = server_game::persistence::read_display_name_report(&database_url).await?;
        for (id, display_name, has_credentials) in report.bot_names {
            let kind = if has_credentials { "person" } else { "bot" };
            println!("{id}\t{display_name}\t{kind}");
        }
        for ids in report.collisions {
            println!("collision\t{}", ids.join(","));
        }
        for (id, display_name, rule) in report.rule_breaking {
            println!("rule\t{id}\t{display_name}\t{rule}");
        }
        return Ok(());
    }

    // `--migrate-only`: apply pending migrations and the display-name fold
    // rebuild (`persistence::connect` runs both) and exit, without binding a
    // port or loading any games.
    //
    // Exists so a deploy can find out whether this build's migrations and
    // fold rebuild apply to the live database *before* it becomes the live
    // server. Migrations otherwise run as a side effect of startup, which fuses
    // two questions that want separate answers: "does the schema change work" and "does
    // the new version serve traffic". Fused, a failing migration takes the
    // site down — the old container has already been replaced and the new
    // one exits, restarts, exits. Asked separately, the old version is still
    // running and the deploy can simply stop.
    //
    // Safe to run against a database an older server is still using: SQLite
    // wraps each migration in a transaction, so a failed one leaves nothing
    // behind, though those before it, or before a fold collision, stay
    // applied. `scripts/deliver/deploy.sh` and Turpin stop the server first and
    // restore the snapshot on failure.
    if std::env::args().any(|arg| arg == "--migrate-only") {
        let pool = server_game::persistence::connect(&database_url).await?;
        let version = server_game::persistence::applied_schema_version(&pool).await?;
        tracing::info!(
            database_url,
            schema_version = version.unwrap_or(0),
            "migrations and fold rebuild applied; exiting (--migrate-only)"
        );
        return Ok(());
    }

    let state = AppState::new(&database_url, public_base_url, email_config)
        .await?
        .with_support_mail(support_mail);
    // A game already under way with an engine seat is played by its bot, which
    // is started here for the games just loaded (71-06, *The model*) and by
    // the Game service for every change after.
    state.resume_bots().await;
    // Turn expiry, move-time reminders and the stall watchdog (#400), and the
    // support-mail poller when configured — everything else this server does
    // lazily stays lazy; see `docs/3.7`.
    spawn_scheduler(state.clone());
    let shutdown_state = state.clone();
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(bind.parse::<SocketAddr>()?).await?;

    tracing::info!(
        %bind,
        database_url,
        app_version = %app_version(),
        api_version = %api::API_VERSION,
        "server-game starting"
    );

    // Build the dictionaries off the request path. Without this the first
    // game created for an edition pays the construction inside its own
    // request — measured at 310ms (sowpods) to 937ms (german) on the
    // production VM, seen by the player as New Game hanging. Detached and
    // blocking-pooled: it is pure CPU, it must not delay the listener, and
    // nothing needs to await it — any request that arrives first simply
    // builds what it needs itself, exactly as before.
    tokio::task::spawn_blocking(|| {
        let started = std::time::Instant::now();
        rules_shared::build_all_dictionaries();
        tracing::info!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            "dictionaries built"
        );
    });

    // The platform asks a container to stop with SIGTERM. Telling the
    // WebSockets first lets each close with 1001, *going away*, which a client
    // reads as "reconnect". The listener's drain does not wait for upgraded
    // connections (hyper hands them to the application), so `begin_shutdown`
    // itself waits a bounded moment for the sockets to write the frame.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        stop_requested().await;
        tracing::info!("stop requested; closing WebSockets and draining");
        shutdown_state.begin_shutdown().await;
    })
    .await?;
    Ok(())
}

/// Resolves when the process is asked to stop: Ctrl-C, or SIGTERM, which is
/// what the container runtime and systemd send.
async fn stop_requested() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
