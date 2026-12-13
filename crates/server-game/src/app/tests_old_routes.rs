//! The tests that pin the old game-changing routes' contracts, until they go.
//!
//! **These go when the old routes go**: `/games/{id}/start`, `/actions`,
//! `/chat`, `/abort`, `/reorder-seats`, `/seats`, `/seats/{n}/remove`,
//! `/seats/{n}/withdraw`, `/seats/{n}/force-resign`, `/remove`, `/invite` and
//! `/invitations/{id}/accept` and `/reject` are deleted in #268 *#71 WP A: Core
//! Game Lifecycle*, and this whole file with them. Every other test in the
//! suite changes a game through `POST /games/{id}/messages`
//! (`tests_send.rs`), where the game's behaviour is tested; what is pinned
//! here is only that the old route still answers as it always did, one or two
//! tests for each.
//!
//! The tests are as they were, so they drive the old routes with raw requests;
//! only the fixtures they start from (`create_two_human_game` and the like)
//! now set a game up through the messages route.

use super::tests::{
    create_claimed_game_and_second_player, create_test_state, create_two_human_game,
    create_two_human_game_waiting, loopback_peer, read_json, register_player, send_admin,
    send_empty_auth, send_json_auth, start_capturing_log_on_this_thread, test_database_url,
};
use super::tests_game_service::{kinds, log};
use super::*;
use crate::game_state::{Invitation, SeatState};
use api::{CreateSeatRequest, GameStateDto, SeatClaim, SeatKind};
use axum::http::Method;
use rules_shared::VariantRules;
use uuid::Uuid;

/// 71-03, design authority ruling 4: a second `/start` changes nothing, so it
/// answers 200 with the game, and neither saves nor announces a start.
#[tokio::test]
async fn a_second_start_answers_the_game_and_saves_and_announces_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let mut events = state.events.subscribe();
    let app = build_router(state.clone());
    let alice = register_player(app.clone(), "Alice").await;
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
                        display_name: "Alice".to_string(),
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
                seed: Some(5),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
            },
        )
        .await,
    )
    .await;
    let start = |app: Router| {
        let path = format!("/games/{}/start", created.id);
        let token = alice.session_token.clone();
        async move {
            send_json_auth(
                app,
                Method::POST,
                &path,
                Some(&token),
                &StartGameRequest::default(),
            )
            .await
        }
    };

    assert_eq!(start(app.clone()).await.status(), StatusCode::OK);
    let mut announced = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(event, GameEventDto::GameStarted { .. }) {
            announced += 1;
        }
    }
    assert_eq!(announced, 1, "the first start announces the game");
    let version = state.read_game(&created.id).await.unwrap().version();

    // Every save rewrites the participant rows with the time it was made, so a
    // marker set here survives only if the second start saves nothing.
    sqlx::query("update game_participants set joined_at = 1 where game_id = ?1")
        .bind(&created.id)
        .execute(&state.db)
        .await
        .unwrap();
    let second: GameStateDto = read_json(start(app).await).await;
    assert_eq!(second.id, created.id, "the answer is still the game");
    let rewritten: i64 = sqlx::query_scalar(
        "select count(*) from game_participants where game_id = ?1 and joined_at <> 1",
    )
    .bind(&created.id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(rewritten, 0, "a second start saves nothing");
    assert!(
        events.try_recv().is_err(),
        "a second start announces nothing"
    );
    assert_eq!(
        state.read_game(&created.id).await.unwrap().version(),
        version,
        "and moves nothing"
    );
    let saved = persistence::load_game(&state.db, &created.id)
        .await
        .unwrap()
        .expect("the game is saved");
    assert_eq!(saved.version(), version, "and saves nothing new");
}

#[tokio::test]
async fn claimed_game_only_starts_for_a_seat_owner() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state);

    let (alice, mallory, created) =
        create_claimed_game_and_second_player(app.clone(), SeatKind::Engine).await;

    let rejected = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/start", created.id),
        Some(&mallory.session_token),
        &StartGameRequest::default(),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);

    let accepted = send_json_auth(
        app,
        Method::POST,
        &format!("/games/{}/start", created.id),
        Some(&alice.session_token),
        &StartGameRequest::default(),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);
}

#[tokio::test]
async fn pass_action_advances_turn_and_records_move() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let started = create_two_human_game(app.clone()).await;
    assert_eq!(started.game.current_seat, 0);

    let response = send_json_auth(
        app,
        Method::POST,
        &format!("/games/{}/actions", started.game.id),
        Some(&started.alice.session_token),
        &GameActionRequest {
            seat_number: 0,
            action: PlayerActionDto::Pass,
        },
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    let updated: GameStateDto = read_json(response).await;
    assert_eq!(updated.status, api::GameStatus::Active);
    assert_eq!(updated.current_seat, 1);
    assert_eq!(updated.moves.len(), 1);
    assert_eq!(updated.moves[0].seat_number, 0);
    assert_eq!(updated.moves[0].move_type, "pass");
}

#[tokio::test]
async fn acting_out_of_turn_returns_bad_request() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let started = create_two_human_game(app.clone()).await;
    assert_eq!(started.game.current_seat, 0);

    // Bob owns seat 1, so this clears the ownership check and reaches
    // the turn-order check underneath it.
    let response = send_json_auth(
        app,
        Method::POST,
        &format!("/games/{}/actions", started.game.id),
        Some(&started.bob.session_token),
        &GameActionRequest {
            seat_number: 1,
            action: PlayerActionDto::Pass,
        },
    )
    .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: api::ApiError = read_json(response).await;
    assert!(body.message.contains("turn"));
}

#[tokio::test]
async fn seated_participant_can_chat_and_it_persists() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state);
    let started = create_two_human_game(app.clone()).await;

    let response = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/chat", started.game.id),
        Some(&started.alice.session_token),
        &PostChatMessageRequest {
            body: "  good luck!  ".to_string(),
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let dto: GameStateDto = read_json(response).await;
    assert_eq!(dto.messages.len(), 1);
    assert_eq!(dto.messages[0].display_name, "Alice");
    // Trimmed, per `post_chat_message`'s own contract.
    assert_eq!(dto.messages[0].body, "good luck!");

    // Shows up for the other seated participant too, via a plain fetch.
    let fetched: GameStateDto = read_json(
        send_empty_auth(
            app,
            Method::GET,
            &format!("/games/{}", started.game.id),
            Some(&started.bob.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(fetched.messages.len(), 1);
    assert_eq!(fetched.messages[0].body, "good luck!");
}

#[tokio::test]
async fn creator_can_abort_a_waiting_game() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let waiting = create_two_human_game_waiting(app.clone()).await;
    assert_eq!(waiting.game.status, api::GameStatus::Waiting);

    let response = send_empty_auth(
        app,
        Method::POST,
        &format!("/games/{}/abort", waiting.game.id),
        Some(&waiting.alice.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let aborted: GameStateDto = read_json(response).await;
    assert_eq!(aborted.status, api::GameStatus::Aborted);
}

#[tokio::test]
async fn creator_can_abort_an_active_game() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let started = create_two_human_game(app.clone()).await;

    // A non-creator can't abort.
    let non_creator = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/abort", started.game.id),
        Some(&started.bob.session_token),
    )
    .await;
    assert_eq!(non_creator.status(), StatusCode::FORBIDDEN);

    // The creator aborts the whole game.
    let response = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/abort", started.game.id),
        Some(&started.alice.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let aborted: GameStateDto = read_json(response).await;
    assert_eq!(aborted.status, api::GameStatus::Aborted);
    assert_eq!(aborted.winner_seat, None, "an abort has no winner");
    assert!(
        aborted.participants.iter().all(|p| p.resigned),
        "every seat is force-resigned by an abort"
    );
    assert_eq!(
        aborted.moves.last().expect("a terminal move").move_type,
        "abort"
    );

    // Aborting again is rejected — the game has already ended.
    let again = send_empty_auth(
        app,
        Method::POST,
        &format!("/games/{}/abort", started.game.id),
        Some(&started.alice.session_token),
    )
    .await;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn force_resign_ends_the_game_regardless_of_whose_turn_it_is() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let started = create_two_human_game(app.clone()).await;
    assert_eq!(started.game.current_seat, 0, "it's Alice's (seat 0) turn");

    let non_creator = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/seats/1/force-resign", started.game.id),
        Some(&started.bob.session_token),
    )
    .await;
    assert_eq!(non_creator.status(), StatusCode::FORBIDDEN);

    // Alice force-resigns Bob (seat 1) even though it's currently seat
    // 0's turn — the whole point of force-resign over self-resign.
    let response = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/seats/1/force-resign", started.game.id),
        Some(&started.alice.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated: GameStateDto = read_json(response).await;
    assert_eq!(updated.status, api::GameStatus::Finished);
    assert_eq!(updated.winner_seat, Some(0));

    let already_finished = send_empty_auth(
        app,
        Method::POST,
        &format!("/games/{}/seats/1/force-resign", started.game.id),
        Some(&started.alice.session_token),
    )
    .await;
    assert_eq!(
        already_finished.status(),
        StatusCode::BAD_REQUEST,
        "the game is already finished"
    );
}

#[tokio::test]
async fn reorder_seats_swaps_turn_order_before_the_game_starts() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let waiting = create_two_human_game_waiting(app.clone()).await;
    assert_eq!(waiting.game.participants[0].display_name, "Alice");
    assert_eq!(waiting.game.participants[1].display_name, "Open seat");

    let response = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/reorder-seats", waiting.game.id),
        Some(&waiting.alice.session_token),
        &api::SwapSeatsRequest {
            seat_a: 0,
            seat_b: 1,
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let reordered: GameStateDto = read_json(response).await;
    // "Bob", not "Open seat" — this is fetched fresh after Bob already
    // accepted (unlike `waiting.game` above, a snapshot from before
    // that), so it reflects `accept_invitation` filling in the real
    // display name of whoever claimed the open seat.
    assert_eq!(reordered.participants[0].display_name, "Bob");
    assert_eq!(reordered.participants[0].seat_number, 0);
    assert_eq!(reordered.participants[1].display_name, "Alice");
    assert_eq!(reordered.participants[1].seat_number, 1);

    // The new order actually determines turn order once started.
    let started: GameStateDto = read_json(
        send_json_auth(
            app,
            Method::POST,
            &format!("/games/{}/start", waiting.game.id),
            Some(&waiting.alice.session_token),
            &StartGameRequest::default(),
        )
        .await,
    )
    .await;
    assert_eq!(started.current_seat, 0);
    assert_eq!(started.participants[0].display_name, "Bob");
}

#[tokio::test]
async fn add_seat_appends_an_invited_seat_and_is_creator_only() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let waiting = create_two_human_game_waiting(app.clone()).await;
    register_player(app.clone(), "Carol").await;

    let non_creator = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/seats", waiting.game.id),
        Some(&waiting.bob.session_token),
        &api::CreateSeatRequest {
            kind: SeatKind::Human,
            display_name: "Carol".to_string(),
            engine_id: None,
            claim: Some(SeatClaim::Named {
                display_name: "Carol".to_string(),
            }),
        },
    )
    .await;
    assert_eq!(non_creator.status(), StatusCode::FORBIDDEN);

    let response = send_json_auth(
        app,
        Method::POST,
        &format!("/games/{}/seats", waiting.game.id),
        Some(&waiting.alice.session_token),
        &api::CreateSeatRequest {
            kind: SeatKind::Human,
            display_name: "Carol".to_string(),
            engine_id: None,
            claim: Some(SeatClaim::Named {
                display_name: "Carol".to_string(),
            }),
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated: GameStateDto = read_json(response).await;
    assert_eq!(updated.participants.len(), 3);
    let new_seat = &updated.participants[2];
    assert_eq!(new_seat.seat_number, 2);
    assert_eq!(new_seat.display_name, "Carol");
    assert_eq!(
        new_seat.invitation_status,
        Some(api::SeatInvitationStatus::Pending),
        "an added seat is invited with it: nothing waits unsent"
    );
}

#[tokio::test]
async fn remove_seat_spends_a_seat_and_keeps_it_and_every_number_until_the_start() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let waiting = create_two_human_game_waiting(app.clone()).await;
    register_player(app.clone(), "Carol").await;
    // Alice(0, creator) / Bob(1, claimed) / Carol(2, not-sent) — remove
    // seat 1 (Bob). The seat is spent, not deleted: it stays in the roster
    // and Carol keeps seat 2 until the start drops the spent seat.
    send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/seats", waiting.game.id),
        Some(&waiting.alice.session_token),
        &api::CreateSeatRequest {
            kind: SeatKind::Human,
            display_name: "Carol".to_string(),
            engine_id: None,
            claim: Some(SeatClaim::Named {
                display_name: "Carol".to_string(),
            }),
        },
    )
    .await;

    let response = send_empty_auth(
        app,
        Method::POST,
        &format!("/games/{}/seats/1/remove", waiting.game.id),
        Some(&waiting.alice.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated: GameStateDto = read_json(response).await;
    assert_eq!(updated.participants.len(), 3, "a removed seat is kept");
    assert_eq!(updated.participants[1].player_id, None);
    assert_eq!(
        updated.participants[1].invitation_status,
        Some(api::SeatInvitationStatus::Rejected),
        "and says it is spent"
    );
    assert_eq!(updated.participants[2].display_name, "Carol");
    assert_eq!(updated.participants[2].seat_number, 2);
}

#[tokio::test]
async fn withdraw_clears_the_claim_and_flips_the_invitation_to_rejected() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let waiting = create_two_human_game_waiting(app.clone()).await;

    let not_the_seat_holder = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/seats/1/withdraw", waiting.game.id),
        Some(&waiting.alice.session_token),
    )
    .await;
    assert_eq!(not_the_seat_holder.status(), StatusCode::FORBIDDEN);

    let response = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/seats/1/withdraw", waiting.game.id),
        Some(&waiting.bob.session_token),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated: GameStateDto = read_json(response).await;
    assert_eq!(updated.participants[1].player_id, None);
    assert_eq!(
        updated.participants[1].invitation_status,
        Some(api::SeatInvitationStatus::Rejected)
    );

    // A spent seat stays spent (GAME-9).
    let again = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/seats/1/withdraw", waiting.game.id),
        Some(&waiting.bob.session_token),
    )
    .await;
    assert_eq!(
        again.status(),
        StatusCode::FORBIDDEN,
        "Bob holds it no longer"
    );

    // GAME-8: the creator may withdraw from their own seat as any player can.
    let creators_own_seat = send_empty_auth(
        app,
        Method::POST,
        &format!("/games/{}/seats/0/withdraw", waiting.game.id),
        Some(&waiting.alice.session_token),
    )
    .await;
    assert_eq!(creators_own_seat.status(), StatusCode::OK);
}

/// 71-04, *Adding an invited seat sends its invitation*: the seat, its
/// `game_invitations` row (keyed by the seat's id, under the ID the seat was
/// added with) and the email are one step, and a second send is refused.
#[tokio::test]
async fn adding_a_seat_sends_its_invitation_with_it_and_a_second_send_is_refused() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let waiting = create_two_human_game_waiting(app.clone()).await;
    register_player(app.clone(), "Carol").await;

    let log = start_capturing_log_on_this_thread();
    let added: GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            &format!("/games/{}/seats", waiting.game.id),
            Some(&waiting.alice.session_token),
            &api::CreateSeatRequest {
                kind: SeatKind::Human,
                display_name: "Carol".to_string(),
                engine_id: None,
                claim: Some(SeatClaim::Named {
                    display_name: "Carol".to_string(),
                }),
            },
        )
        .await,
    )
    .await;
    let log_text = log.text();
    assert!(
        log_text.contains("carol@example.com"),
        "expected an email addressed to carol@example.com, got log:\n{log_text}"
    );
    assert_eq!(
        added.participants[2].invitation_status,
        Some(api::SeatInvitationStatus::Pending)
    );

    let rows = persistence::get_invitations_for_game(&state.db, &waiting.game.id)
        .await
        .unwrap();
    let seat_two = state
        .read_game(&waiting.game.id)
        .await
        .unwrap()
        .seats()
        .get(2)
        .cloned()
        .unwrap();
    let for_carol: Vec<_> = rows
        .iter()
        .filter(|row| row.seat_id == seat_two.id)
        .collect();
    assert_eq!(for_carol.len(), 1, "one invitation for the seat's life");
    assert_eq!(
        Some(&crate::game_state::InvitationId(for_carol[0].id.clone())),
        seat_two.pending_invitation(),
        "the row carries the ID the seat was added with"
    );
    assert_eq!(for_carol[0].status, "pending");
    assert!(for_carol[0].invited_player_id.is_some());

    let resent = send_json_auth(
        app,
        Method::POST,
        &format!("/games/{}/invite", waiting.game.id),
        Some(&waiting.alice.session_token),
        &api::InvitePlayerRequest {
            invited_display_name: Some("Carol".to_string()),
            invited_email: None,
            seat_number: 2,
        },
    )
    .await;
    assert_eq!(resent.status(), StatusCode::BAD_REQUEST);
    let problem: serde_json::Value = read_json(resent).await;
    assert_eq!(problem["reason"], "SEAT_INVITATION_PENDING");
}

#[tokio::test]
async fn named_invitation_shows_up_and_claims_the_seat_on_accept() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state);

    let alice = register_player(app.clone(), "Alice").await;
    let bob = register_player(app.clone(), "Bob").await;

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
                        display_name: "Alice".to_string(),
                        engine_id: None,
                        claim: Some(SeatClaim::Creator),
                    },
                    CreateSeatRequest {
                        kind: SeatKind::Human,
                        display_name: "Bob".to_string(),
                        engine_id: None,
                        claim: Some(SeatClaim::Named {
                            display_name: "Bob".to_string(),
                        }),
                    },
                ],
                seed: Some(1),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
            },
        )
        .await,
    )
    .await;
    assert_eq!(created.participants[1].player_id, None);

    let bob_games: Vec<api::GameSummaryDto> = read_json(
        send_empty_auth(app.clone(), Method::GET, "/games", Some(&bob.session_token)).await,
    )
    .await;
    let summary = bob_games
        .iter()
        .find(|summary| summary.id == created.id)
        .expect("Bob should see the game he was named-invited to");
    assert_eq!(summary.relationship, api::GameRelationship::InvitedByName);
    let invitation_id = summary.invitation_id.clone().expect("invitation id");

    // A stranger who wasn't invited can't accept Bob's named invitation.
    let mallory = register_player(app.clone(), "Mallory").await;
    let stolen = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/invitations/{invitation_id}/accept"),
        Some(&mallory.session_token),
    )
    .await;
    // Signed in and not allowed is 403, not 401 (#450): a 401 would tell
    // the client its session had ended and sign Mallory out.
    assert_eq!(stolen.status(), StatusCode::FORBIDDEN);

    let accepted: GameStateDto = read_json(
        send_empty_auth(
            app,
            Method::POST,
            &format!("/invitations/{invitation_id}/accept"),
            Some(&bob.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(
        accepted.participants[1].player_id.as_deref(),
        Some(bob.player_id.as_str())
    );
}

#[tokio::test]
async fn open_invitation_is_claimed_by_only_the_first_acceptor() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state);

    let alice = register_player(app.clone(), "Alice").await;
    let bob = register_player(app.clone(), "Bob").await;
    let mallory = register_player(app.clone(), "Mallory").await;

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
                        display_name: "Alice".to_string(),
                        engine_id: None,
                        claim: Some(SeatClaim::Creator),
                    },
                    CreateSeatRequest {
                        kind: SeatKind::Human,
                        display_name: "Open seat".to_string(),
                        engine_id: None,
                        claim: Some(SeatClaim::Open),
                    },
                ],
                seed: Some(1),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
            },
        )
        .await,
    )
    .await;

    let mallory_games: Vec<api::GameSummaryDto> = read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            "/games",
            Some(&mallory.session_token),
        )
        .await,
    )
    .await;
    let invitation_id = mallory_games
        .iter()
        .find(|summary| summary.id == created.id)
        .expect("the open seat should be visible to any signed-in player")
        .invitation_id
        .clone()
        .expect("invitation id");

    let bob_accept = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/invitations/{invitation_id}/accept"),
        Some(&bob.session_token),
    )
    .await;
    assert_eq!(bob_accept.status(), StatusCode::OK);

    // Mallory loses the race — the seat is already Bob's.
    let mallory_accept = send_empty_auth(
        app,
        Method::POST,
        &format!("/invitations/{invitation_id}/accept"),
        Some(&mallory.session_token),
    )
    .await;
    assert_eq!(mallory_accept.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn rejecting_a_named_invitation_removes_it_without_claiming_the_seat() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state);

    let alice = register_player(app.clone(), "Alice").await;
    let bob = register_player(app.clone(), "Bob").await;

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
                        display_name: "Alice".to_string(),
                        engine_id: None,
                        claim: Some(SeatClaim::Creator),
                    },
                    CreateSeatRequest {
                        kind: SeatKind::Human,
                        display_name: "Bob".to_string(),
                        engine_id: None,
                        claim: Some(SeatClaim::Named {
                            display_name: "Bob".to_string(),
                        }),
                    },
                ],
                seed: Some(1),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
            },
        )
        .await,
    )
    .await;

    let bob_games: Vec<api::GameSummaryDto> = read_json(
        send_empty_auth(app.clone(), Method::GET, "/games", Some(&bob.session_token)).await,
    )
    .await;
    let invitation_id = bob_games
        .iter()
        .find(|summary| summary.id == created.id)
        .expect("Bob should see the invitation")
        .invitation_id
        .clone()
        .expect("invitation id");

    let reject_response = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/invitations/{invitation_id}/reject"),
        Some(&bob.session_token),
    )
    .await;
    assert_eq!(reject_response.status(), StatusCode::OK);

    let fetched: GameStateDto = read_json(
        send_empty_auth(
            app,
            Method::GET,
            &format!("/games/{}", created.id),
            Some(&alice.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(fetched.participants[1].player_id, None);
}

#[tokio::test]
async fn removing_a_finished_game_hides_it_from_only_that_player() {
    let database_url = test_database_url();
    let state = create_test_state(&database_url).await;
    let app = build_router(state.clone());

    let started = create_two_human_game(app.clone()).await;
    let response = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/actions", started.game.id),
        Some(&started.alice.session_token),
        &GameActionRequest {
            seat_number: 0,
            action: PlayerActionDto::Resign,
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let remove_response = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{}/remove", started.game.id),
        Some(&started.alice.session_token),
    )
    .await;
    assert_eq!(remove_response.status(), StatusCode::OK);

    let alice_games: Vec<api::GameSummaryDto> = read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            "/games",
            Some(&started.alice.session_token),
        )
        .await,
    )
    .await;
    assert!(
        !alice_games
            .iter()
            .any(|summary| summary.id == started.game.id),
        "Alice removed this game, it should no longer appear in her list"
    );

    let bob_games: Vec<api::GameSummaryDto> = read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            "/games",
            Some(&started.bob.session_token),
        )
        .await,
    )
    .await;
    assert!(
        bob_games
            .iter()
            .any(|summary| summary.id == started.game.id),
        "Bob never removed this game, it should still appear in his list"
    );
}

/// Each route that changes a game, driven over HTTP, leaves its row in the log
/// with the account that made the change: the adapters really reach the
/// service, which the source scan above only says they could.
#[tokio::test]
async fn every_route_that_changes_a_game_leaves_a_row_naming_who_made_the_change() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let waiting = create_two_human_game_waiting(app.clone()).await;
    let (alice, bob) = (&waiting.alice, &waiting.bob);
    let id = waiting.game.id.clone();
    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        ["created", "invitation_accepted"],
        "the create route, and the accept route"
    );
    assert_eq!(rows[0].actor_id.as_deref(), Some(alice.player_id.as_str()));
    assert_eq!(rows[1].actor_id.as_deref(), Some(bob.player_id.as_str()));

    let start = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/start"),
        Some(&alice.session_token),
        &StartGameRequest::default(),
    )
    .await;
    assert_eq!(start.status(), StatusCode::OK);
    // A second start changes nothing and adds no row.
    let again = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/start"),
        Some(&alice.session_token),
        &StartGameRequest::default(),
    )
    .await;
    assert_eq!(again.status(), StatusCode::OK);

    let pass = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/actions"),
        Some(&alice.session_token),
        &GameActionRequest {
            seat_number: 0,
            action: PlayerActionDto::Pass,
        },
    )
    .await;
    assert_eq!(pass.status(), StatusCode::OK);
    let chat = send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/chat"),
        Some(&bob.session_token),
        &PostChatMessageRequest {
            body: "hi".to_string(),
        },
    )
    .await;
    assert_eq!(chat.status(), StatusCode::OK);

    let forced = send_admin(
        app.clone(),
        Method::POST,
        &format!("/admin/games/{id}/force-end"),
        loopback_peer(),
        None::<&()>,
    )
    .await;
    assert_eq!(forced.status(), StatusCode::OK);
    let hidden = send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{id}/remove"),
        Some(&alice.session_token),
    )
    .await;
    assert_eq!(hidden.status(), StatusCode::OK);

    let rows = log(&state, &id).await;
    assert_eq!(
        kinds(&rows),
        [
            "created",
            "invitation_accepted",
            "started",
            "passed",
            "chat_posted",
            "finished",
            "seat_hidden"
        ]
    );
    let actors: Vec<Option<&str>> = rows.iter().map(|row| row.actor_id.as_deref()).collect();
    assert_eq!(
        actors,
        [
            Some(alice.player_id.as_str()),
            Some(bob.player_id.as_str()),
            Some(alice.player_id.as_str()),
            Some(alice.player_id.as_str()),
            Some(bob.player_id.as_str()),
            Some(game_service::ADMINISTRATOR),
            Some(alice.player_id.as_str()),
        ]
    );
    let seqs: Vec<i64> = rows.iter().map(|row| row.seq).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5, 6, 7]);

    // And the game, read back over the wire, is at the version of its last
    // change that moved one: the hide moved none.
    let game: api::GameStateDto = read_json(
        send_empty_auth(
            app,
            Method::GET,
            &format!("/games/{id}"),
            Some(&alice.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(game.version, rows[5].version);
    assert_eq!(rows[6].version, rows[5].version);
}

// ---- a legacy seat nothing was sent for, and `/invite` and `/accept` -----------
//
// The staged seat, the separate send and the answer by invitation ID have no
// counterpart in the messages route (an added seat is sent with it, and a seat
// is answered by its id), so these exist only for the old routes.

/// A waiting game as an old database holds one: Alice's seat, and a second the
/// creator staged and never sent, so it has no row in `game_invitations` and
/// carries the ID derived for such a seat.
async fn staged_game(state: &AppState, alice: &str, invitation: Invitation) -> String {
    let mut game = GameSession::new(
        Uuid::new_v4().to_string(),
        vec![
            Seat::claimed(
                Some(PlayerId(alice.to_string())),
                "Alice".to_string(),
                api::SeatKind::Human,
                None,
            ),
            Seat::invited(invitation, "Staged".to_string()),
        ],
        Some(alice.to_string()),
        7,
        VariantRules::official(),
        3600,
    );
    let derived = crate::game_state::unsent_invitation_id(&game.id, game.seats()[1].id);
    if let SeatState::Invited { id, .. } = &mut game.seats_mut()[1].state {
        *id = derived;
    }
    game_service::create(state, &game, alice).await.unwrap();
    let id = game.id.clone();
    state.insert_game(game).await;
    id
}

async fn invite(
    app: &Router,
    token: &str,
    game_id: &str,
    name: Option<&str>,
) -> axum::http::Response<axum::body::Body> {
    send_json_auth(
        app.clone(),
        Method::POST,
        &format!("/games/{game_id}/invite"),
        Some(token),
        &InvitePlayerRequest {
            invited_display_name: name.map(str::to_string),
            invited_email: None,
            seat_number: 1,
        },
    )
    .await
}

async fn accept(
    app: &Router,
    token: &str,
    invitation_id: &str,
) -> axum::http::Response<axum::body::Body> {
    send_empty_auth(
        app.clone(),
        Method::POST,
        &format!("/invitations/{invitation_id}/accept"),
        Some(token),
    )
    .await
}

async fn status_of_seat_one(app: &Router, token: &str, game_id: &str) -> api::GameStateDto {
    read_json(
        send_empty_auth(
            app.clone(),
            Method::GET,
            &format!("/games/{game_id}"),
            Some(token),
        )
        .await,
    )
    .await
}

#[tokio::test]
async fn a_staged_seat_shows_not_sent_and_inviting_sends_an_invitation_the_seat_owns() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let dave = super::tests::register_player(app.clone(), "Dave").await;
    let id = staged_game(&state, &alice.player_id, Invitation::Open).await;
    let shown = status_of_seat_one(&app, &alice.session_token, &id).await;
    assert_eq!(
        shown.participants[1].invitation_status,
        Some(api::SeatInvitationStatus::NotSent),
        "nothing was sent, and the client can offer to"
    );

    let sent = invite(&app, &alice.session_token, &id, None).await;
    assert_eq!(sent.status(), StatusCode::OK);
    let sent: api::GameInvitationDto = read_json(sent).await;

    assert!(
        !sent.id.contains("-seat-"),
        "a link's ID is random, never derived: {}",
        sent.id
    );
    let shown = status_of_seat_one(&app, &alice.session_token, &id).await;
    assert_eq!(
        shown.participants[1].invitation_status,
        Some(api::SeatInvitationStatus::Pending)
    );
    let rows = persistence::get_invitations_for_game(&state.db, &id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, sent.id);
    {
        let game = state.read_game(&id).await.unwrap();
        assert_eq!(
            game.seats()[1].pending_invitation().map(|i| i.0.as_str()),
            Some(sent.id.as_str()),
            "the seat's invitation is the one sent"
        );
    }
    // Sent twice is refused, and the seat is taken through the one sent.
    assert_eq!(
        invite(&app, &alice.session_token, &id, None).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        accept(&app, &dave.session_token, &sent.id).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        log(&state, &id).await.last().unwrap().kind,
        "invitation_accepted"
    );
    assert!(
        log(&state, &id)
            .await
            .iter()
            .any(|row| row.kind == "invitation_sent")
    );
}

#[tokio::test]
async fn inviting_somebody_the_seat_is_not_for_is_refused_and_writes_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let bob = super::tests::register_player(app.clone(), "Bob").await;
    super::tests::register_player(app.clone(), "Carol").await;
    let open = staged_game(&state, &alice.player_id, Invitation::Open).await;
    let for_bob = staged_game(
        &state,
        &alice.player_id,
        Invitation::ByName {
            player: PlayerId(bob.player_id.clone()),
        },
    )
    .await;

    // An open seat is not Carol's, and Bob's is not Carol's.
    for id in [&open, &for_bob] {
        let refused = invite(&app, &alice.session_token, id, Some("Carol")).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(
            persistence::get_invitations_for_game(&state.db, id)
                .await
                .unwrap()
                .is_empty(),
            "no row was written"
        );
        let shown = status_of_seat_one(&app, &alice.session_token, id).await;
        assert_eq!(
            shown.participants[1].invitation_status,
            Some(api::SeatInvitationStatus::NotSent)
        );
    }
}

#[tokio::test]
async fn an_account_the_invitation_was_not_sent_to_cannot_accept_it() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let bob = super::tests::register_player(app.clone(), "Bob").await;
    let carol = super::tests::register_player(app.clone(), "Carol").await;
    let id = staged_game(
        &state,
        &alice.player_id,
        Invitation::ByName {
            player: PlayerId(bob.player_id.clone()),
        },
    )
    .await;
    let sent: api::GameInvitationDto =
        read_json(invite(&app, &alice.session_token, &id, Some("Bob")).await).await;

    assert!(
        accept(&app, &carol.session_token, &sent.id)
            .await
            .status()
            .is_client_error()
    );
    {
        let game = state.read_game(&id).await.unwrap();
        assert!(
            game.seats()[1].pending_invitation().is_some(),
            "still waiting"
        );
        assert_eq!(game.seats()[1].holder(), None);
    }
    assert_eq!(
        accept(&app, &bob.session_token, &sent.id).await.status(),
        StatusCode::OK
    );
}

/// A row of `game_invitations` records an invitation; the seat is what decides
/// whose it is. A row the seat is not waiting on takes nothing, whatever its
/// status and whichever seat it names.
#[tokio::test]
async fn a_row_the_seat_is_not_waiting_on_takes_no_seat() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let dave = super::tests::register_player(app.clone(), "Dave").await;
    let id = staged_game(&state, &alice.player_id, Invitation::Open).await;
    let seat = SeatId(game_seat_one(&state, &id).await);

    for (row, status) in [
        ("stale-cancelled", "cancelled"),
        ("stale-rejected", "rejected"),
        ("stale-accepted", "accepted"),
        // Pending, but not the invitation the seat is waiting on.
        ("stale-pending", "pending"),
    ] {
        persistence::create_invitation(&state.db, row, &id, None, &alice.player_id, seat, None)
            .await
            .unwrap();
        if status != "pending" {
            persistence::update_invitation_status(&state.db, row, status)
                .await
                .unwrap();
        }
        assert!(
            accept(&app, &dave.session_token, row)
                .await
                .status()
                .is_client_error(),
            "{row} takes no seat"
        );
    }
    let game = state.read_game(&id).await.unwrap();
    assert_eq!(game.seats()[1].holder(), None);
    assert!(game.seats()[1].pending_invitation().is_some());
}

async fn game_seat_one(state: &AppState, id: &str) -> u32 {
    state.read_game(id).await.unwrap().seats()[1].id.0
}
