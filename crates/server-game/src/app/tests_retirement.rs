//! A seat retired outside a move — by the move time limit or by the
//! creator's force-resign — hands the turn on with no move of a player's, so
//! these prove the engine now on turn plays anyway (TIME-3,
//! `docs/4.1.0-rules.md`). Both retirements are changes made through the Game
//! service, which publishes each to the game's channel
//! (`game_service::submit`). The engine seat's bot, running from the start,
//! hears it there, so each case fails without the publish: the engine seat
//! stays on turn until it, too, is retired for exceeding the move time limit.

use super::tests::{
    create_test_state, read_json, register_player, send_empty_auth, send_json_auth,
    test_database_url, wait_for_game,
};
use super::tests_send::*;
use super::*;
use api::game::{GameEventDto, GameStateDto};
use api::{CreateSeatRequest, SeatClaim, SeatKind};
use axum::http::Method;
use game_wire::GameUpdate;

struct HumanHumanEngine {
    game_id: String,
    alice: api::PlayerSessionDto,
    bob: api::PlayerSessionDto,
}

/// Alice (the creator, seat 0), Bob (seat 1) and a greedy engine (seat 2),
/// started and moved on to Bob's turn by Alice passing, so the engine is
/// next after Bob and Alice after the engine.
async fn start_with_bob_on_turn(app: Router, prefix: &str) -> HumanHumanEngine {
    let alice = register_player(app.clone(), &format!("{prefix}Alice")).await;
    let bob = register_player(app.clone(), &format!("{prefix}Bob")).await;
    let created: GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&alice.session_token),
            &api::CreateGameRequest {
                seats: vec![
                    CreateSeatRequest {
                        kind: SeatKind::Human,
                        display_name: format!("{prefix}Alice"),
                        engine_id: None,
                        claim: Some(SeatClaim::Creator),
                    },
                    CreateSeatRequest {
                        kind: SeatKind::Human,
                        display_name: format!("{prefix}Bob"),
                        engine_id: None,
                        claim: Some(SeatClaim::Named {
                            display_name: format!("{prefix}Bob"),
                        }),
                    },
                    CreateSeatRequest {
                        kind: SeatKind::Engine,
                        display_name: "Greedy".to_string(),
                        engine_id: Some("greedy-v1".to_string()),
                        claim: None,
                    },
                ],
                seed: Some(7),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
                start: false,
            },
        )
        .await,
    )
    .await;

    // A game made through `POST /games` gives its seats the ids 0, 1, 2.
    accepted(send_accept(app.clone(), &bob.session_token, &created.id, 1).await).await;
    let started = started_game(app.clone(), &alice.session_token, &created.id).await;
    assert_eq!(started.status, api::GameStatus::Active);
    assert_eq!(started.current_seat, 0);

    accepted(send_pass(app.clone(), &alice.session_token, &created.id, 0).await).await;
    let passed = read_game_old(app, &alice.session_token, &created.id).await;
    assert_eq!(
        passed.current_seat, 1,
        "Bob should be on turn after Alice passes"
    );

    HumanHumanEngine {
        game_id: created.id,
        alice,
        bob,
    }
}

async fn make_turn_overdue(state: &AppState, game_id: &str) {
    let mut game = state.lock_game(game_id).await.expect("game should exist");
    game.turn_started_at = 0;
}

/// Waits for the engine's bot, which no request waits for, to hand the turn
/// back to Alice.
async fn wait_for_alice_on_turn(state: &AppState, game_id: &str) {
    wait_for_game(state, game_id, "the engine has played", |game| {
        game.current_seat == 0
    })
    .await;
}

/// The engine has played once Bob is retired: the turn is back with Alice,
/// the engine's own move is recorded after Bob's retirement, and nothing
/// retired the engine.
fn assert_engine_played_after(game: &GameSession, bob_exit: &str) {
    assert_eq!(game.status, api::GameStatus::Active);
    assert_eq!(
        game.current_seat, 0,
        "the engine should have played and handed the turn to Alice"
    );
    let exit = game
        .moves
        .iter()
        .position(|record| record.seat_number == 1 && record.move_type == bob_exit)
        .expect("Bob's retirement should be recorded");
    let engine_move = game.moves[exit + 1..]
        .iter()
        .find(|record| record.seat_number == 2)
        .expect("the engine should have moved after Bob's retirement");
    assert_ne!(
        engine_move.move_type, "timeout",
        "the engine should have played, not been retired"
    );
}

#[tokio::test]
async fn the_timeout_sweep_lets_the_next_engine_play() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = start_with_bob_on_turn(app, "Sweep").await;
    make_turn_overdue(&state, &started.game_id).await;

    assert_eq!(expire_overdue_turns(&state).await, 0);

    wait_for_alice_on_turn(&state, &started.game_id).await;
    // What is stored, so the engine's move was saved, not only held in memory.
    let saved = persistence::load_game(&state.db, &started.game_id)
        .await
        .expect("load should succeed")
        .expect("game should be saved");
    assert_engine_played_after(&saved, "timeout");
}

#[tokio::test]
async fn a_timeout_found_by_a_request_lets_the_next_engine_play() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = start_with_bob_on_turn(app.clone(), "Lazy").await;
    make_turn_overdue(&state, &started.game_id).await;

    let response = send_empty_auth(
        app,
        Method::GET,
        &format!("/games/{}", started.game_id),
        Some(&started.alice.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    wait_for_alice_on_turn(&state, &started.game_id).await;
    let game = state
        .read_game(&started.game_id)
        .await
        .expect("game should exist");
    assert_engine_played_after(&game, "timeout");
}

#[tokio::test]
async fn a_timeout_that_leaves_the_game_running_is_not_announced_as_a_finish() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = start_with_bob_on_turn(app.clone(), "Announce").await;
    // No search permit is free, so the engine cannot move yet and the
    // retirement is the one change the watcher has to read.
    let permits = u32::try_from(state.engine_limit.available_permits()).expect("few permits");
    let _held = state
        .engine_limit
        .acquire_many(permits)
        .await
        .expect("the semaphore is open");
    let mut updates = watch(&state, &started.game_id, &started.bob).await;
    make_turn_overdue(&state, &started.game_id).await;

    let response = send_empty_auth(
        app,
        Method::GET,
        &format!("/games/{}", started.game_id),
        Some(&started.bob.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let first = tokio::time::timeout(Duration::from_secs(60), updates.next())
        .await
        .expect("the retirement should be announced");
    let Some(GameUpdate::Game { view, because }) = first else {
        panic!("a game's state");
    };
    assert!(
        matches!(because, Some(GameEventDto::TimedOut { seat: 1 })),
        "the change announced is the retirement: {because:?}"
    );
    assert!(
        !view.status.is_over(),
        "two seats still play, so the game is not finished: {:?}",
        view.status
    );
}

#[tokio::test]
async fn a_force_resign_lets_the_next_engine_play() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = start_with_bob_on_turn(app.clone(), "Force").await;

    accepted(send_force_resign(app, &started.alice.session_token, &started.game_id, 1).await).await;

    wait_for_alice_on_turn(&state, &started.game_id).await;
    let game = state
        .read_game(&started.game_id)
        .await
        .expect("game should exist");
    assert_engine_played_after(&game, "force_resign");
}
