//! Each game has its own read-write lock, and a deleted game answers as one
//! that never existed.
//!
//! Rules: #71's design, *How the version uses Tokio* and *Can a handler save
//! a game that has been deleted?*: a request on one game does not wait on
//! another game's lock (a listing, which visits every game, does wait); a
//! path that only reads takes a read guard and shares the game with other
//! readers; the map's lock is held only to find, insert or remove a game; the
//! deleter takes the game's write lock, sets `deleted` and removes the game, so
//! a handler that found the game before the removal and locks it afterwards,
//! to read or to write, answers as for a game that does not exist and saves
//! nothing.
//!
//! These tests hold a game's lock themselves, which stands in for a request
//! that is mid-way through the game's work, and then watch what other
//! requests do.
use super::tests::{
    create_test_state, create_two_human_game, loopback_peer, read_json, register_player,
    send_admin, send_empty_auth, send_json_auth, test_database_url,
};
use super::*;
use api::{CreateSeatRequest, GameStateDto, SeatClaim, SeatKind};
use axum::http::Method;
use std::time::Duration;

/// Long enough for a request that is not blocked to finish, on a loaded
/// machine; a request that is blocked never does.
const FINISHES: Duration = Duration::from_secs(10);

/// Long enough that a request that is going to finish has, and a blocked one
/// is still waiting.
const STILL_WAITING: Duration = Duration::from_millis(300);

/// How many tasks are waiting for the game's lock, besides the one the test
/// holds: the map's `Arc` and the guard's account for two owners, and each
/// task that found the game before the lock was taken holds a third.
fn waiters(guard: &GameGuard) -> usize {
    Arc::strong_count(GameGuard::rwlock(guard)) - 2
}

/// The game's write lock, for a test that stands in for a request mid-way
/// through the game's work. A lock that is not given fails the test rather
/// than hanging it.
async fn hold(state: &AppState, game_id: &str) -> GameGuard {
    tokio::time::timeout(FINISHES, state.lock_game(game_id))
        .await
        .expect("the test should be given the game's lock")
        .expect("the game exists")
}

async fn until_waiting(guard: &GameGuard, count: usize) {
    tokio::time::timeout(FINISHES, async {
        while waiters(guard) < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the request should reach the game's lock");
}

async fn reason_of(response: axum::http::Response<axum::body::Body>) -> (StatusCode, ApiError) {
    let status = response.status();
    (status, read_json(response).await)
}

/// A waiting game for somebody else: its creator and an engine.
pub(super) async fn another_game(app: Router, creator_name: &str) -> (GameStateDto, String) {
    let creator = register_player(app.clone(), creator_name).await;
    let created: GameStateDto = read_json(
        send_json_auth(
            app,
            Method::POST,
            "/games",
            Some(&creator.session_token),
            &CreateGameRequest {
                seats: vec![
                    CreateSeatRequest {
                        kind: SeatKind::Human,
                        display_name: creator_name.to_string(),
                        engine_id: None,
                        claim: Some(SeatClaim::Creator),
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
    (created, creator.session_token)
}

async fn game_rows(state: &AppState, game_id: &str) -> i64 {
    sqlx::query_scalar("select count(*) from games where id = ?1")
        .bind(game_id)
        .fetch_one(&state.db)
        .await
        .expect("count should succeed")
}

/// What a game that never existed answers, for the same request.
async fn answer_for_no_such_game(app: Router, token: &str) -> (StatusCode, ApiError) {
    reason_of(
        send_json_auth(
            app,
            Method::POST,
            "/games/no-such-game/chat",
            Some(token),
            &PostChatMessageRequest {
                body: "hello".to_string(),
            },
        )
        .await,
    )
    .await
}

#[tokio::test]
async fn a_message_after_the_game_is_deleted_is_answered_as_for_a_game_that_does_not_exist() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = create_two_human_game(app.clone()).await;
    let game_id = started.game.id.clone();
    let (never_status, never_error) =
        answer_for_no_such_game(app.clone(), &started.alice.session_token).await;

    // A save is part-way through: it holds the game's lock. The deleter, which
    // the admin route and the sweep share (`delete_game`), queues behind it.
    let mut notices = state.deleted_games.subscribe();
    let busy = hold(&state, &game_id).await;
    let deleter = tokio::spawn({
        let state = state.clone();
        let game_id = game_id.clone();
        async move { delete_game(&state, &game_id).await }
    });
    until_waiting(&busy, 1).await;

    // A chat message that found the game before it is removed, and waits for
    // its lock behind the deleter.
    let chat = tokio::spawn({
        let app = app.clone();
        let token = started.alice.session_token.clone();
        let uri = format!("/games/{game_id}/chat");
        async move {
            send_json_auth(
                app,
                Method::POST,
                &uri,
                Some(&token),
                &PostChatMessageRequest {
                    body: "too late".to_string(),
                },
            )
            .await
        }
    });
    until_waiting(&busy, 2).await;

    // The save finishes and the deleter runs: the rows go, the flag is set, the
    // game leaves the map, and the notice goes out once.
    drop(busy);
    assert!(
        tokio::time::timeout(FINISHES, deleter)
            .await
            .unwrap()
            .unwrap()
            .expect("delete")
    );

    let (status, error) =
        reason_of(tokio::time::timeout(FINISHES, chat).await.unwrap().unwrap()).await;
    assert_eq!(status, never_status);
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error.reason, Some(Reason::GameNotFound));
    assert_eq!(error.reason, never_error.reason);
    assert_eq!(error.message, never_error.message);
    assert_eq!(
        game_rows(&state, &game_id).await,
        0,
        "the handler must not save a game that was deleted, which would insert its row again"
    );
    assert!(!state.games.read().await.contains_key(&game_id));
    assert_eq!(
        tokio::time::timeout(FINISHES, notices.recv())
            .await
            .unwrap()
            .unwrap(),
        game_id,
        "`delete_game` sends the deleted notice"
    );
    assert!(
        notices.try_recv().is_err(),
        "and sends it once, with no second sender behind it"
    );
}

#[tokio::test]
async fn a_seat_swap_after_the_game_is_deleted_saves_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let (game, token) = another_game(app.clone(), "Dora").await;

    let busy = hold(&state, &game.id).await;
    let deleter = tokio::spawn({
        let state = state.clone();
        let game_id = game.id.clone();
        async move { delete_game(&state, &game_id).await }
    });
    until_waiting(&busy, 1).await;
    let swap = tokio::spawn({
        let app = app.clone();
        let uri = format!("/games/{}/reorder-seats", game.id);
        async move {
            send_json_auth(
                app,
                Method::POST,
                &uri,
                Some(&token),
                &SwapSeatsRequest {
                    seat_a: 0,
                    seat_b: 1,
                },
            )
            .await
        }
    });
    until_waiting(&busy, 2).await;
    drop(busy);
    assert!(
        tokio::time::timeout(FINISHES, deleter)
            .await
            .unwrap()
            .unwrap()
            .expect("delete")
    );

    let (status, error) =
        reason_of(tokio::time::timeout(FINISHES, swap).await.unwrap().unwrap()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error.reason, Some(Reason::GameNotFound));
    assert_eq!(game_rows(&state, &game.id).await, 0);
}

#[tokio::test]
async fn the_deleter_takes_the_games_lock_and_sets_deleted_before_it_removes_the_game() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = create_two_human_game(app.clone()).await;
    let game_id = started.game.id.clone();
    let handle = state.game_handle(&game_id).await.expect("in the map");

    let busy = hold(&state, &game_id).await;
    let delete = tokio::spawn({
        let app = app.clone();
        let uri = format!("/admin/games/{game_id}");
        async move { send_admin::<()>(app, Method::DELETE, &uri, loopback_peer(), None).await }
    });
    tokio::time::sleep(STILL_WAITING).await;
    assert!(
        !delete.is_finished(),
        "a delete must wait for a save in progress to finish"
    );
    assert!(
        state.games.read().await.contains_key(&game_id),
        "and the game stays in the map until it has the lock"
    );

    drop(busy);
    let response = tokio::time::timeout(FINISHES, delete)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        tokio::time::timeout(FINISHES, handle.read())
            .await
            .expect("a deleted game's lock is free")
            .deleted,
        "a holder of the game's handle must find it deleted"
    );
    assert!(!state.games.read().await.contains_key(&game_id));
    assert!(state.lock_game(&game_id).await.is_none());
    assert!(state.read_game(&game_id).await.is_none());
}

/// A request on another game, and nothing wider: a listing visits every game
/// and does wait (`a_listing_waits_for_a_game_that_is_busy`).
#[tokio::test]
async fn a_request_on_one_game_does_not_wait_for_another_games_lock() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let one = create_two_human_game(app.clone()).await;
    let (other, other_token) = another_game(app.clone(), "Erin").await;

    // Somebody is part-way through the first game's work, and a request for
    // that game is waiting behind them.
    let busy = hold(&state, &one.game.id).await;
    let blocked = tokio::spawn({
        let app = app.clone();
        let uri = format!("/games/{}", one.game.id);
        let token = one.alice.session_token.clone();
        async move { send_empty_auth(app, Method::GET, &uri, Some(&token)).await }
    });
    until_waiting(&busy, 1).await;

    let read = tokio::time::timeout(
        FINISHES,
        send_empty_auth(
            app.clone(),
            Method::GET,
            &format!("/games/{}", other.id),
            Some(&other_token),
        ),
    )
    .await
    .expect("a request on another game must not wait for this one");
    assert_eq!(read.status(), StatusCode::OK);

    let wrote = tokio::time::timeout(
        FINISHES,
        send_json_auth(
            app.clone(),
            Method::POST,
            &format!("/games/{}/chat", other.id),
            Some(&other_token),
            &PostChatMessageRequest {
                body: "still here".to_string(),
            },
        ),
    )
    .await
    .expect("a write to another game must not wait for this one");
    assert_eq!(wrote.status(), StatusCode::OK);

    // Nor does the map's own lock wait on a game: creating a game inserts into
    // the map while a request sits waiting for the first game.
    let (third, _) = tokio::time::timeout(FINISHES, another_game(app.clone(), "Fay"))
        .await
        .expect("creating a game must not wait for another game's lock");
    assert!(state.games.read().await.contains_key(&third.id));

    // The waiting request is still waiting, and finishes when the lock is free.
    assert!(!blocked.is_finished());
    drop(busy);
    let response = tokio::time::timeout(FINISHES, blocked)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

/// What 4.2.3 says about waiting: a listing visits each game in turn, so it
/// waits on one that is busy, which is why the games list is not a "request on
/// another game".
#[tokio::test]
async fn a_listing_waits_for_a_game_that_is_busy() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let one = create_two_human_game(app.clone()).await;

    let busy = hold(&state, &one.game.id).await;
    let listing = tokio::spawn({
        let app = app.clone();
        let token = one.alice.session_token.clone();
        async move { send_empty_auth(app, Method::GET, "/games", Some(&token)).await }
    });
    tokio::time::sleep(STILL_WAITING).await;
    assert!(!listing.is_finished(), "a listing waits for a busy game");

    drop(busy);
    let response = tokio::time::timeout(FINISHES, listing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn readers_share_a_game_and_a_writer_waits_for_them() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let one = create_two_human_game(app.clone()).await;
    let uri = format!("/games/{}", one.game.id);

    // A reader is part-way through the game: its read guard is held.
    let reader = tokio::time::timeout(FINISHES, state.read_game(&one.game.id))
        .await
        .unwrap()
        .expect("the game exists");

    // Another read of the game does not wait for it.
    let read = tokio::time::timeout(
        FINISHES,
        send_empty_auth(
            app.clone(),
            Method::GET,
            &uri,
            Some(&one.alice.session_token),
        ),
    )
    .await
    .expect("a read must not wait for another read");
    assert_eq!(read.status(), StatusCode::OK);

    // A write does.
    let chat = tokio::spawn({
        let app = app.clone();
        let token = one.alice.session_token.clone();
        let uri = format!("{uri}/chat");
        async move {
            send_json_auth(
                app,
                Method::POST,
                &uri,
                Some(&token),
                &PostChatMessageRequest {
                    body: "after the reader".to_string(),
                },
            )
            .await
        }
    });
    tokio::time::sleep(STILL_WAITING).await;
    assert!(!chat.is_finished(), "a write waits for a reader");

    drop(reader);
    let response = tokio::time::timeout(FINISHES, chat).await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_read_after_the_game_is_deleted_is_answered_as_for_a_game_that_does_not_exist() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let started = create_two_human_game(app.clone()).await;
    let game_id = started.game.id.clone();

    let busy = hold(&state, &game_id).await;
    let deleter = tokio::spawn({
        let state = state.clone();
        let game_id = game_id.clone();
        async move { delete_game(&state, &game_id).await }
    });
    until_waiting(&busy, 1).await;
    // The read found the game before the delete, and queues behind it.
    let read = tokio::spawn({
        let app = app.clone();
        let uri = format!("/games/{game_id}");
        let token = started.alice.session_token.clone();
        async move { send_empty_auth(app, Method::GET, &uri, Some(&token)).await }
    });
    until_waiting(&busy, 2).await;

    drop(busy);
    tokio::time::timeout(FINISHES, deleter)
        .await
        .unwrap()
        .unwrap()
        .expect("delete");
    let (status, error) =
        reason_of(tokio::time::timeout(FINISHES, read).await.unwrap().unwrap()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error.reason, Some(Reason::GameNotFound));
}
