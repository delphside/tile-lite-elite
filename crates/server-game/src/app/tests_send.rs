//! The one way the server suite changes a game: `POST /games/{game_id}/messages`
//! (71-05, *The interface layer*), one helper per kind of message, so no test
//! writes the route's JSON by hand.
//!
//! Every helper answers the raw response, so a test says what status and reason
//! it expects; `accepted` and `refused` read the two outcomes. A seat before the
//! start is named by its id, in play by its number; a game made through
//! `POST /games` gives its seats the ids 0, 1, 2 in the order they were listed.
//!
//! The old routes (`/start`, `/actions`, `/chat`, `/abort`, the seat routes,
//! `/invite`, `/accept`, `/reject`, `/remove`) are driven only by the tests that
//! pin them, in `tests_old_routes.rs`.

use super::tests::{read_json, send_empty_auth, send_json_auth};
use super::*;
use api::game::{AcceptedDto, GameMessageDto as M, NewSeatDto};
use api::{MoveCandidateDto, TileDto};
use axum::body::Body;
use axum::http::Method;

pub(super) type Answer = axum::http::Response<Body>;

/// A message, signed in as `token` or not signed in at all.
pub(super) async fn send_message(
    app: Router,
    token: Option<&str>,
    game_id: &str,
    message: M,
) -> Answer {
    send_json_auth(
        app,
        Method::POST,
        &format!("/games/{game_id}/messages"),
        token,
        &message,
    )
    .await
}

/// The 200 and its body.
pub(super) async fn accepted(response: Answer) -> AcceptedDto {
    assert_eq!(response.status(), StatusCode::OK);
    read_json(response).await
}

/// The refusal a client reads: its status and its reason.
pub(super) async fn refused(response: Answer, status: u16, reason: Reason) -> api::ApiError {
    assert_eq!(response.status().as_u16(), status);
    let error: api::ApiError = read_json(response).await;
    assert_eq!(error.reason, Some(reason), "{}", error.sentence());
    error
}

/// The game as the old read route still answers it, for a test that asserts
/// on fields the new view has not got (the ratings, the participants).
pub(super) async fn read_game_old(app: Router, token: &str, game_id: &str) -> api::GameStateDto {
    let response =
        send_empty_auth(app, Method::GET, &format!("/games/{game_id}"), Some(token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    read_json(response).await
}

pub(super) async fn send_start(app: Router, token: &str, game_id: &str) -> Answer {
    send_message(app, Some(token), game_id, M::Start).await
}

/// A start that must succeed, answered with the game as the old read route
/// shows it.
pub(super) async fn started_game(app: Router, token: &str, game_id: &str) -> api::GameStateDto {
    accepted(send_start(app.clone(), token, game_id).await).await;
    read_game_old(app, token, game_id).await
}

pub(super) async fn send_place(
    app: Router,
    token: &str,
    game_id: &str,
    seat: u8,
    candidate: MoveCandidateDto,
) -> Answer {
    send_message(app, Some(token), game_id, M::Place { seat, candidate }).await
}

pub(super) async fn send_pass(app: Router, token: &str, game_id: &str, seat: u8) -> Answer {
    send_message(app, Some(token), game_id, M::Pass { seat }).await
}

pub(super) async fn send_exchange(
    app: Router,
    token: &str,
    game_id: &str,
    seat: u8,
    tiles: Vec<TileDto>,
) -> Answer {
    send_message(app, Some(token), game_id, M::Exchange { seat, tiles }).await
}

pub(super) async fn send_resign(app: Router, token: &str, game_id: &str, seat: u8) -> Answer {
    send_message(app, Some(token), game_id, M::Resign { seat }).await
}

pub(super) async fn send_force_resign(app: Router, token: &str, game_id: &str, seat: u8) -> Answer {
    send_message(app, Some(token), game_id, M::ForceResign { seat }).await
}

pub(super) async fn send_abort(app: Router, token: &str, game_id: &str) -> Answer {
    send_message(app, Some(token), game_id, M::Abort).await
}

pub(super) async fn send_add_seat(
    app: Router,
    token: &str,
    game_id: &str,
    seat: NewSeatDto,
) -> Answer {
    send_message(app, Some(token), game_id, M::SeatAdded { seat }).await
}

pub(super) async fn send_swap(app: Router, token: &str, game_id: &str, a: u32, b: u32) -> Answer {
    send_message(app, Some(token), game_id, M::SeatsSwapped { a, b }).await
}

/// A seat given up: the creator's removal of any seat, or its own player's
/// withdrawal.
pub(super) async fn send_withdraw(app: Router, token: &str, game_id: &str, seat: u32) -> Answer {
    send_message(app, Some(token), game_id, M::SeatWithdrawn { seat }).await
}

pub(super) async fn send_accept(app: Router, token: &str, game_id: &str, seat: u32) -> Answer {
    send_message(app, Some(token), game_id, M::InvitationAccepted { seat }).await
}

pub(super) async fn send_decline(app: Router, token: &str, game_id: &str, seat: u32) -> Answer {
    send_message(app, Some(token), game_id, M::InvitationDeclined { seat }).await
}

pub(super) async fn send_chat(app: Router, token: &str, game_id: &str, body: &str) -> Answer {
    send_message(
        app,
        Some(token),
        game_id,
        M::ChatPosted {
            body: body.to_string(),
        },
    )
    .await
}

/// A game hidden from the caller's own list, by their seat's id, or by the
/// creator who holds none (`None`).
pub(super) async fn send_hide(
    app: Router,
    token: &str,
    game_id: &str,
    seat: Option<u32>,
) -> Answer {
    send_message(app, Some(token), game_id, M::Hide { seat }).await
}

/// The claim route, where a link is followed.
pub(super) async fn send_claim(app: Router, token: Option<&str>, invitation: &str) -> Answer {
    send_empty_auth(
        app,
        Method::POST,
        &format!("/invitations/{invitation}/claim"),
        token,
    )
    .await
}
