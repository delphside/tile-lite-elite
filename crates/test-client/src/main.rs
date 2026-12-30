//! `test-client`: signs in, subscribes to games and logs what arrives
//! (71-test-approach, *A test client, as its own crate*: #10's skeleton, a
//! client minus an engine).
//!
//! ```text
//! TLE_TEST_USER=alice TLE_TEST_PASSWORD=… test-client --url http://localhost:3000
//! test-client --url … --game <id> --game <id>
//! ```
//!
//! With no `--game` it subscribes to every game on the account's list when it
//! starts: the server has no socket for the list of seats yet, so a game that
//! arrives later needs a restart. Credentials come from the environment, never
//! from a file or an argument; the token is never logged, and neither is a
//! rack.

use clap::Parser;
use game_wire::{GameId, GameLink, GameUpdate, LinkError};
use test_client::{Endpoint, ExternalLink, Session};

#[derive(Parser)]
#[command(
    about = "Signs in to a Tile Lite Elite server, subscribes to games and logs what arrives"
)]
struct Args {
    /// The server, as `http://host:port` or `https://host`.
    #[arg(
        long,
        env = "TLE_TEST_SERVER_URL",
        default_value = "http://localhost:3000"
    )]
    url: String,
    /// The account's display name.
    #[arg(long, env = "TLE_TEST_USER")]
    user: String,
    /// A game to watch; repeat for several. Default: every game in the list.
    #[arg(long = "game")]
    games: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .init();
    let args = Args::parse();
    // The cookie and the password come from the environment only, never an
    // argument: a command line is visible to every process on the machine.
    let endpoint = Endpoint::new(args.url).with_cookie(std::env::var("TLE_TEST_COOKIE").ok());
    let password = std::env::var("TLE_TEST_PASSWORD")
        .map_err(|_| "TLE_TEST_PASSWORD is not set, or is not text")?;
    let session = Session::sign_in(&endpoint, &args.user, &password)
        .await
        .map_err(|error| format!("sign-in failed: {error:?}"))?;
    tracing::info!(player_id = session.player_id(), ?session, "signed in");

    let games: Vec<GameId> = if args.games.is_empty() {
        let list: Vec<api::game::GameSummaryDto> = session
            .get("/games")
            .await
            .map_err(|error| format!("reading the list failed: {error:?}"))?;
        list.into_iter().map(|game| GameId(game.id)).collect()
    } else {
        args.games.into_iter().map(GameId).collect()
    };

    let mut link = ExternalLink::new(session);
    for game in &games {
        match link.subscribe(game).await {
            Ok(()) => tracing::info!(game_id = %game.0, "subscribed"),
            Err(error) => tracing::warn!(game_id = %game.0, ?error, "could not subscribe"),
        }
    }

    loop {
        match link.on_event().await {
            Ok(GameUpdate::Game { view, because }) => tracing::info!(
                game_id = %view.game_id.0,
                version = view.version,
                turn = view.turn,
                status = ?view.status,
                current_seat = view.current_seat,
                because = ?because,
                "state"
            ),
            Ok(GameUpdate::Seats(seats)) => tracing::info!(seats = seats.len(), "seats"),
            Ok(GameUpdate::GameRemoved(id)) => {
                tracing::info!(game_id = %id.0, "game removed");
            }
            Err(LinkError::Closed) => {
                for game in &games {
                    if let Some(end) = link.end_of(game) {
                        tracing::info!(game_id = %game.0, ?end, "stream ended");
                    }
                }
                return Ok(());
            }
        }
    }
}
