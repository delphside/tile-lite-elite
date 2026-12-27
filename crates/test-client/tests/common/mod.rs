//! The server the component tests run against: their own, started in-process
//! on `127.0.0.1:0` with a temporary SQLite database, or, where
//! `TLE_TEST_SERVER_URL` is set, the running server it names, so the same tests
//! cover the external transport on a real server. `TLE_TEST_COOKIE` is the
//! access cookie Rehearsal's proxy wants. A proxy replaces the address each
//! client claims, so every account there comes from one address and meets the
//! registration limit (4.4.1): run such a server's tests one at a time.
//!
//! The in-process server is `server_game`'s own `AppState` and router, the
//! pair the binary serves, so it differs from a deployed one only in its
//! database and in having no proxy in front.

#![allow(dead_code)] // each test file uses what it needs

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use api::game::GameEventDto;
use game_wire::{GameUpdate, GameView};
use server_game::AppState;
use server_game::email::EmailConfig;
use test_client::{Client, Endpoint, WaitError};

/// Long enough for a slow CI runner; a fast machine never waits it out.
pub const PATIENCE: Duration = Duration::from_secs(20);
/// How long "nothing arrives" is watched for.
pub const QUIET: Duration = Duration::from_millis(400);

pub struct TestServer {
    pub endpoint: Endpoint,
    /// The in-process server's state; `None` for a server named by the
    /// environment.
    pub state: Option<AppState>,
    database: Option<PathBuf>,
    task: Option<tokio::task::JoinHandle<()>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

impl TestServer {
    pub async fn start() -> Self {
        if let Some(url) = std::env::var("TLE_TEST_SERVER_URL")
            .ok()
            .filter(|url| !url.is_empty())
        {
            return Self {
                endpoint: Endpoint::new(url).with_cookie(std::env::var("TLE_TEST_COOKIE").ok()),
                state: None,
                database: None,
                task: None,
                stop: None,
            };
        }
        let path = std::env::temp_dir().join(format!(
            "tile-lite-elite-test-client-{}.sqlite3",
            uuid::Uuid::new_v4()
        ));
        std::fs::File::create(&path).expect("the temporary database file is created");
        let state = AppState::new(
            &format!("sqlite://{}", path.display()),
            "http://127.0.0.1:8080".to_string(),
            EmailConfig::new(None, "Tile Lite Elite <noreply@example.com>".to_string()),
        )
        .await
        .expect("the server's state starts");
        let app = server_game::build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port is free");
        let address = listener.local_addr().expect("the listener has an address");
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .expect("the server serves");
        });
        Self {
            endpoint: Endpoint::new(format!("http://{address}")),
            state: Some(state),
            database: Some(path),
            task: Some(task),
            stop: Some(stop),
        }
    }

    /// Stops listening, as a server that has gone away: the next request to
    /// it finds nothing there. Only the in-process server can be stopped.
    pub async fn stop_listening(&mut self) {
        if let (Some(stop), Some(task)) = (self.stop.take(), self.task.take()) {
            let _ = stop.send(());
            let _ = task.await;
        }
    }

    /// Whether the admin routes, which answer the loopback only, are in reach.
    pub fn admin_reachable(&self) -> bool {
        self.endpoint.base_url.contains("://127.0.0.1")
            || self.endpoint.base_url.contains("://localhost")
    }

    /// Registers a client under a name no other run of these tests used, as a
    /// server named by the environment keeps its accounts.
    pub async fn client(&self, name: &str) -> Client {
        Client::register(&self.endpoint, &unique(name))
            .await
            .expect("the account registers")
    }

    /// `DELETE /admin/games/{id}`.
    pub async fn admin_delete(&self, game_id: &str) {
        let answer = reqwest::Client::new()
            .delete(format!("{}/admin/games/{game_id}", self.endpoint.base_url))
            .send()
            .await
            .expect("the admin route answers");
        assert_eq!(answer.status(), 204, "the admin deletes the game");
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
        if let Some(path) = &self.database {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// `T-` marks a test account, as the browser suite's names do
/// (`e2e/naming.ts`).
fn unique(name: &str) -> String {
    let run = uuid::Uuid::new_v4().simple().to_string();
    format!("T-{name}-{}", &run[..8])
}

/// The state an update carries, and the event that made it.
pub fn game_of(update: GameUpdate) -> (GameView, Option<GameEventDto>) {
    match update {
        GameUpdate::Game { view, because } => (view, because),
        other => panic!("expected a game's state, got {other:?}"),
    }
}

/// The next update is the game's opening state, and `then` is where it stands.
pub async fn opening(client: &mut Client) -> GameView {
    let (view, because) = game_of(
        client
            .next_update(PATIENCE)
            .await
            .expect("the game's opening state comes"),
    );
    assert_eq!(because, None, "the opening state has no cause");
    view
}

/// What a watcher is told of one change: its very next update is the game at
/// `version`, caused by the event `expect` accepts. Nothing else comes first,
/// which is what *within one update* means.
pub async fn sees(
    client: &mut Client,
    version: i64,
    expect: impl Fn(&GameEventDto) -> bool,
) -> GameView {
    let (view, because) = game_of(client.next_update(PATIENCE).await.unwrap_or_else(
        |error: WaitError| {
            panic!(
                "{} was told nothing of version {version}: {error:?}",
                client.display_name()
            )
        },
    ));
    assert_eq!(
        view.version,
        version,
        "{}'s next update is the change just made",
        client.display_name()
    );
    let because = because.expect("a change carries its event");
    assert!(expect(&because), "unexpected cause {because:?}");
    view
}
