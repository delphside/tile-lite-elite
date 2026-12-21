//! A seat retired outside a move — by the move time limit or by the
//! creator's force-resign — hands the turn on with no move to trigger the
//! engines, so these prove the engine now on turn plays anyway. Each was
//! shown red before `play_engine_turns_after_retirement` existed: the
//! engine seat stayed on turn until it, too, was retired for exceeding the
//! move time limit.

use super::*;
use crate::app::tests::{
    create_test_state, read_json, register_player, send_empty_auth, send_json_auth,
    test_database_url,
};
use api::{
    CreateSeatRequest, GameActionRequest, GameStateDto, GameSummaryDto, PlayerActionDto, SeatClaim,
    SeatKind,
};
use axum::http::Method;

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
            &CreateGameRequest {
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
            },
        )
        .await,
    )
    .await;

    let bob_games: Vec<GameSummaryDto> = read_json(
        send_empty_auth(app.clone(), Method::GET, "/games", Some(&bob.session_token)).await,
    )
    .await;
    let invitation_id = bob_games
        .iter()
        .find(|summary| summary.id == created.id)
        .and_then(|summary| summary.invitation_id.clone())
        .expect("Bob's named invitation should be in his games list");
    let accepted = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/invitations/{invitation_id}/accept"),
        Some(&bob.session_token),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);

    let started: GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            &format!("/games/{}/start", created.id),
            Some(&alice.session_token),
            &StartGameRequest::default(),
        )
        .await,
    )
    .await;
    assert_eq!(started.status, api::GameStatus::Active);
    assert_eq!(started.current_seat, 0);

    let passed: GameStateDto = read_json(
        send_json_auth(
            app,
            Method::POST,
            &format!("/games/{}/actions", created.id),
            Some(&alice.session_token),
            &GameActionRequest {
                seat_number: 0,
                action: PlayerActionDto::Pass,
            },
        )
        .await,
    )
    .await;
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
    let mut games = state.games.write().await;
    let game = games.get_mut(game_id).expect("game should exist");
    game.turn_started_at = 0;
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

    // The sweep spawns the engine turns rather than awaiting them, so wait
    // for the saved game: the save is the spawned task's last step, which
    // also proves the engine's move was saved, not only held in memory.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let saved = persistence::load_game(&state.db, &started.game_id)
            .await
            .expect("load should succeed")
            .expect("game should be saved");
        if saved.current_seat == 0 {
            assert_engine_played_after(&saved, "timeout");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the engine never played after the sweep retired Bob"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_timeout_found_by_a_request_lets_the_next_engine_play() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = start_with_bob_on_turn(app.clone(), "Lazy").await;
    make_turn_overdue(&state, &started.game_id).await;

    let fetched: GameStateDto = read_json(
        send_empty_auth(
            app,
            Method::GET,
            &format!("/games/{}", started.game_id),
            Some(&started.alice.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(fetched.current_seat, 0);

    let games = state.games.read().await;
    assert_engine_played_after(
        games.get(&started.game_id).expect("game should exist"),
        "timeout",
    );
}

#[tokio::test]
async fn a_timeout_that_leaves_the_game_running_is_not_announced_as_a_finish() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = start_with_bob_on_turn(app.clone(), "Announce").await;
    make_turn_overdue(&state, &started.game_id).await;
    let mut events = state.events.subscribe();

    send_empty_auth(
        app,
        Method::GET,
        &format!("/games/{}", started.game_id),
        Some(&started.bob.session_token),
    )
    .await;

    let first = events
        .try_recv()
        .expect("the retirement should be announced");
    assert!(
        matches!(first, GameEventDto::StateUpdated { .. }),
        "two seats still play, so the game is not finished: {first:?}"
    );
}

#[tokio::test]
async fn a_force_resign_lets_the_next_engine_play() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = start_with_bob_on_turn(app.clone(), "Force").await;

    let response = send_empty_auth(
        app,
        Method::POST,
        &format!("/games/{}/seats/1/force-resign", started.game_id),
        Some(&started.alice.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let games = state.games.read().await;
    assert_engine_played_after(
        games.get(&started.game_id).expect("game should exist"),
        "force_resign",
    );
}
