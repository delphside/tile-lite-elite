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

use super::tests::{loopback_peer, read_json, send_admin, send_empty_auth, send_json_auth};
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
pub(super) async fn read_game_old(
    app: Router,
    token: &str,
    game_id: &str,
) -> api::game::GameStateDto {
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
pub(super) async fn started_game(
    app: Router,
    token: &str,
    game_id: &str,
) -> api::game::GameStateDto {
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

pub(super) async fn send_call_off(app: Router, token: &str, game_id: &str) -> Answer {
    send_message(app, Some(token), game_id, M::CallOff).await
}

/// The administrator's abort, which takes a game not started as well as one in
/// play, and leaves it on its creator's list (GAME-11).
pub(super) async fn force_end(app: Router, game_id: &str) {
    let response = send_admin::<()>(
        app,
        Method::POST,
        &format!("/admin/games/{game_id}/force-end"),
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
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

/// An emailed link's accept.
pub(super) async fn send_accept_by_link(
    app: Router,
    token: Option<&str>,
    invitation: &str,
) -> Answer {
    send_empty_auth(
        app,
        Method::POST,
        &format!("/invitations/{invitation}/accept"),
        token,
    )
    .await
}

/// An emailed link's decline.
pub(super) async fn send_decline_by_link(
    app: Router,
    token: Option<&str>,
    invitation: &str,
) -> Answer {
    send_empty_auth(
        app,
        Method::POST,
        &format!("/invitations/{invitation}/decline"),
        token,
    )
    .await
}

/// The updates an account is told of a game, read as the server's stream reads
/// them, with the opening state already taken: what the next call returns is
/// what happened after.
pub(super) async fn watch(
    state: &AppState,
    game_id: &str,
    player: &api::PlayerSessionDto,
) -> super::events::GameUpdates {
    let mut updates =
        super::events::updates_for(state, game_id, &PlayerId(player.player_id.clone()))
            .await
            .expect("the account may watch the game");
    assert!(
        matches!(
            updates.next().await,
            Some(game_wire::GameUpdate::Game { because: None, .. })
        ),
        "a subscription opens with the game as it is"
    );
    updates
}

/// What the channel was sent since it was last read. The channel holds the
/// newest state only, so changes read together are one update: a test that
/// counts changes reads after each.
pub(super) async fn published(
    updates: &mut super::events::GameUpdates,
) -> Vec<game_wire::GameUpdate> {
    let mut told = Vec::new();
    while let Ok(Some(update)) =
        tokio::time::timeout(Duration::from_millis(30), updates.next()).await
    {
        told.push(update);
    }
    told
}

/// The name a game's view gives the player of the seat at this index.
pub(super) fn seat_name(game: &api::game::GameStateDto, index: usize) -> &str {
    let id = game.seats[index]
        .player_id
        .as_deref()
        .expect("the seat has a player");
    &game
        .players
        .iter()
        .find(|player| player.id == id)
        .expect("the game names the player")
        .display_name
}

/// What the game did to the ratings, as saved: the account, its rating
/// before and its rating after, one row for each seat that was rated.
pub(super) async fn rating_rows(state: &AppState, game_id: &str) -> Vec<(String, f64, f64)> {
    sqlx::query_as::<_, (String, f64, f64)>(
        "select player_id, rating_before, rating_after from rating_history \
         where game_id = ?1 order by player_id",
    )
    .bind(game_id)
    .fetch_all(&state.db)
    .await
    .unwrap()
}

/// The id of the one seat of this game that anybody may take, found on the
/// open-seats list as a player looking for a game finds it.
pub(super) async fn open_seat_of(app: Router, token: &str, game_id: &str) -> u32 {
    let open: Vec<api::game::OpenSeatDto> =
        read_json(send_empty_auth(app, Method::GET, "/open-seats", Some(token)).await).await;
    open.iter()
        .find(|seat| seat.game_id == game_id)
        .expect("the open seat should appear on the open-seats list")
        .seat
}

/// The account of the bot that plays Greedy: the one the server's bot list names
/// for it, which a seat for that bot is added by.
pub(super) fn greedy_account(state: &AppState) -> String {
    state
        .bot_list
        .named("greedy-v1")
        .expect("the server runs Greedy")
        .account
        .0
        .clone()
}
