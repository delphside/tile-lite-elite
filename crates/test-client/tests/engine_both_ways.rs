//! The same engine plays the same move through the glue and through the
//! external transport (71-test-wp-a; 71-test-approach, *An engine run both
//! ways*).
//!
//! The glue is the server's own `Bot<InProcessLink>`: an engine seat of a
//! game is played by it, inside the server. The external transport is
//! `Bot<ExternalLink>`: the same bot, code and engine, on a link that signs in
//! and speaks HTTP and the WebSocket. Two games with the same seed deal the
//! same racks, so the two engines face the same positions, and every move of
//! the one game must be the move of the other.
//!
//! **A `Bot<ExternalLink>` signs in as an ordinary test account** holding the
//! seat, and is a human seat to the server. A listed bot's account cannot be
//! signed in to by design (71-09: it has no password and no address, and a
//! password sign-in to it always fails), and a session is only ever made by a
//! sign-in, so the link has no way in as the bot's own account. The server's
//! own `Bot<InProcessLink>` plays as the account; nothing is added to a bot to
//! let the test client in.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use engine_core::GreedyEngine;
use game_wire::{
    Bot, GameId, GameView, MoveKind, MoveRecord, SearchLimit, SeatId, SeatRef, SubmitError,
};
use test_client::{Client, NewGame};
use tokio::sync::Semaphore;

const SEED: u64 = 20_261_213;
/// Moves compared: enough for the engine to have answered a position it
/// created itself, a few times over.
const MOVES: usize = 6;

/// A move without its timing, which is the one thing the two ways differ in.
#[derive(Debug, PartialEq)]
struct Played {
    number: i64,
    seat: u8,
    kind: MoveKind,
    main_word: Option<String>,
    score_delta: i32,
    positions: Vec<(u8, u8)>,
}

fn played(moves: &[MoveRecord]) -> Vec<Played> {
    moves
        .iter()
        .take(MOVES)
        .map(|m| Played {
            number: m.number,
            seat: m.seat,
            kind: m.kind,
            main_word: m.main_word.clone(),
            score_delta: m.score_delta,
            positions: m.positions.iter().map(|p| (p.x, p.y)).collect(),
        })
        .collect()
}

/// Watches until `MOVES` moves have been made, and returns the view that shows
/// them.
async fn until_moves(watcher: &mut Client) -> GameView {
    loop {
        let update = watcher
            .next_update(PATIENCE)
            .await
            .expect("the game goes on being played");
        let (view, _) = game_of(update);
        if view.moves.len() >= MOVES {
            return view;
        }
    }
}

#[tokio::test]
async fn the_same_engine_plays_the_same_moves_through_the_glue_and_the_external_transport() {
    let server = TestServer::start().await;
    let (mut spectator, mut first, second) = (
        server.client("spectator").await,
        server.client("first").await,
        server.client("second").await,
    );

    // Through the glue: two engine seats, played by the server's own bots,
    // watched by their creator, who holds no seat.
    let glue_game = spectator
        .create_game(
            &NewGame::new()
                .engine("greedy-v1")
                .engine("greedy-v1")
                .seed(SEED),
        )
        .await
        .unwrap()
        .game_id;
    spectator.watch(&glue_game).await.unwrap();
    opening(&mut spectator).await;
    spectator.start(&glue_game).await.unwrap();
    let through_the_glue = until_moves(&mut spectator).await;

    // Through the external transport: the same two seats, each held by an
    // account whose `Bot<ExternalLink>` plays it.
    let external_game = first
        .create_game(
            &NewGame::new()
                .own("First")
                .named(second.display_name())
                .seed(SEED),
        )
        .await
        .unwrap()
        .game_id;
    second.accept(&external_game, SeatId(1)).await.unwrap();
    first.watch(&external_game).await.unwrap();
    opening(&mut first).await;
    let bots = [
        bot_for(&first, &external_game, SeatId(0)).await,
        bot_for(&second, &external_game, SeatId(1)).await,
    ];
    let bots: Vec<_> = bots
        .into_iter()
        .map(|bot| tokio::spawn(bot.run()))
        .collect();
    first.start(&external_game).await.unwrap();
    let through_the_link = until_moves(&mut first).await;

    let glue = played(&through_the_glue.moves);
    let external = played(&through_the_link.moves);
    assert_eq!(glue.len(), MOVES);
    assert!(
        glue.iter()
            .all(|m| m.kind == MoveKind::Place && m.main_word.is_some()),
        "the engine plays words, so the comparison has something to compare: {glue:?}"
    );
    assert_eq!(
        glue, external,
        "the same engine, the same position, the same move"
    );

    // Both games are put away, and the external bots end with their game.
    put_away(&spectator, &glue_game).await;
    put_away(&first, &external_game).await;
    for bot in bots {
        tokio::time::timeout(PATIENCE, bot)
            .await
            .expect("a bot ends with its game")
            .unwrap();
    }
}

/// Aborts the game, unless it has already played itself out: two engines on a
/// fast server may finish before the test gets to it.
async fn put_away(creator: &Client, game: &GameId) {
    match creator.abort(game).await {
        Ok(_) => {}
        Err(SubmitError::Refused(body)) if body.reason == Some(api::Reason::GameAlreadyEnded) => {}
        Err(other) => panic!("the game is not put away: {other:?}"),
    }
}

/// A bot over its own link on the account's session, subscribed to the game
/// and playing the seat.
async fn bot_for(account: &Client, game: &GameId, seat: SeatId) -> Bot<test_client::ExternalLink> {
    let mut link = account.new_link();
    link.subscribe(game)
        .await
        .expect("the bot's seat may watch");
    Bot::new(
        link,
        SeatRef {
            game_id: game.clone(),
            seat,
        },
        &GreedyEngine::new(),
        None,
        SearchLimit {
            permits: Arc::new(Semaphore::new(2)),
            turn_timeout: Duration::from_secs(5),
        },
    )
    .expect("the engine starts at its default level")
}
