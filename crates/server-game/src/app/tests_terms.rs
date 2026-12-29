//! What the creator may do to a whole game before it starts, through the
//! route: change its edition and its time per move, and call it off (71-03,
//! *Changing the terms* and *Calling off a game*).

use super::tests::{
    create_test_state, read_json, register_player, send_empty_auth, test_database_url,
};
use super::tests_game_service::{broken, fail_next_saves};
use super::tests_messages::{accept_link, create, game_with_a_link, human, log_rows, send};
use super::tests_send::*;
use super::*;
use api::game::{ChatContentDto, GameMessageDto as M, GameSummaryDto};
use api::{PlayerSessionDto, SeatClaim};
use axum::http::Method;

const LEAST: u64 = api::settings::MIN_MOVE_TIME_LIMIT_SECONDS;

/// Alice's game, whose seats are hers, Bob's (joined) and Carol's (invited).
struct Waiting {
    state: AppState,
    id: String,
    alice: PlayerSessionDto,
    bob: PlayerSessionDto,
    carol: PlayerSessionDto,
}

async fn waiting() -> Waiting {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let alice = register_player(app(), "Alice").await;
    let bob = register_player(app(), "Bob").await;
    let carol = register_player(app(), "Carol").await;
    let named = |name: &str| SeatClaim::Named {
        display_name: name.to_string(),
    };
    let id = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Bob", named("Bob")),
            human("Carol", named("Carol")),
        ],
    )
    .await;
    accepted(send_accept(app(), &bob.session_token, &id, 1).await).await;
    Waiting {
        state,
        id,
        alice,
        bob,
        carol,
    }
}

impl Waiting {
    async fn send(&self, who: &PlayerSessionDto, message: M) -> Answer {
        send(&self.state, &who.session_token, &self.id, message).await
    }

    async fn version(&self) -> i64 {
        self.state.read_game(&self.id).await.unwrap().version()
    }

    async fn listed(&self, who: &PlayerSessionDto) -> Option<GameSummaryDto> {
        let games: Vec<GameSummaryDto> = read_json(
            send_empty_auth(
                build_router(self.state.clone()),
                Method::GET,
                "/games",
                Some(&who.session_token),
            )
            .await,
        )
        .await;
        games.into_iter().find(|game| game.id == self.id)
    }

    /// What the chat holds, as the caller reads it.
    async fn chat(&self, who: &PlayerSessionDto) -> Vec<ChatContentDto> {
        let game: api::game::GameStateDto = read_json(
            send_empty_auth(
                build_router(self.state.clone()),
                Method::GET,
                &format!("/games/{}", self.id),
                Some(&who.session_token),
            )
            .await,
        )
        .await;
        game.messages
            .into_iter()
            .map(|entry| entry.content)
            .collect()
    }

    async fn forget_activity(&self) {
        sqlx::query("update games set last_activity_at = 0 where id = ?1")
            .bind(&self.id)
            .execute(&self.state.db)
            .await
            .unwrap();
    }

    async fn activity(&self) -> i64 {
        sqlx::query_scalar("select last_activity_at from games where id = ?1")
            .bind(&self.id)
            .fetch_one(&self.state.db)
            .await
            .unwrap()
    }
}

fn to_edition(name: &str) -> M {
    M::EditionChanged {
        variant: name.to_string(),
    }
}

fn to_limit(move_time_limit_seconds: u64) -> M {
    M::MoveTimeLimitChanged {
        move_time_limit_seconds,
    }
}

#[tokio::test]
async fn the_creator_alone_changes_the_terms_and_calls_the_game_off() {
    let game = waiting().await;
    let version = game.version().await;
    // A player who joined, one invited and a stranger to the game.
    let dave = register_player(build_router(game.state.clone()), "Dave").await;
    for who in [&game.bob, &game.carol, &dave] {
        for message in [to_edition("german"), to_limit(LEAST), M::CallOff] {
            refused(game.send(who, message).await, 403, Reason::NotGameCreator).await;
        }
    }
    assert_eq!(game.version().await, version);

    // With no seat of her own she is the creator still.
    accepted(game.send(&game.alice, M::SeatWithdrawn { seat: 0 }).await).await;
    for message in [to_edition("german"), to_limit(LEAST), M::CallOff] {
        accepted(game.send(&game.alice, message).await).await;
    }
}

/// Each change is saved, logged under its creator, kept as an entry of the
/// chat that every member reads, and new to everybody but the creator; it
/// leaves the seats and the invitation as they were.
#[tokio::test]
async fn a_change_of_terms_is_saved_logged_and_told_to_every_member() {
    let game = waiting().await;
    let seats = game
        .state
        .read_game(&game.id)
        .await
        .unwrap()
        .seats()
        .to_vec();
    let logged = log_rows(&game.state, &game.id).await.len();

    for (message, entry, kind) in [
        (
            to_edition("german"),
            ChatContentDto::EditionChanged {
                variant: "german".to_string(),
            },
            "edition_changed",
        ),
        (
            to_limit(LEAST),
            ChatContentDto::MoveTimeLimitChanged {
                move_time_limit_seconds: LEAST,
            },
            "move_time_limit_changed",
        ),
    ] {
        game.forget_activity().await;
        accepted(game.send(&game.alice, message.clone()).await).await;
        assert!(game.activity().await > 0, "{kind} is activity (RET-3)");
        let last = log_rows(&game.state, &game.id).await.pop().unwrap();
        assert_eq!(last.0, kind);
        assert_eq!(last.1.as_deref(), Some(game.alice.player_id.as_str()));
        for who in [&game.alice, &game.bob, &game.carol] {
            assert_eq!(game.chat(who).await.last(), Some(&entry), "{kind}");
        }

        // The value it now has changes nothing and says nothing.
        let (version, said) = (game.version().await, game.chat(&game.bob).await.len());
        accepted(game.send(&game.alice, message).await).await;
        assert_eq!(game.version().await, version);
        assert_eq!(game.chat(&game.bob).await.len(), said);
    }
    assert_eq!(log_rows(&game.state, &game.id).await.len(), logged + 2);

    let received = |listed: Option<GameSummaryDto>| listed.unwrap().last_message_received_at;
    assert_eq!(received(game.listed(&game.alice).await), None);
    assert!(received(game.listed(&game.bob).await).is_some());
    assert!(received(game.listed(&game.carol).await).is_some());

    let saved = persistence::load_game(&game.state.db, &game.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.variant, "german");
    assert_eq!(saved.move_time_limit_seconds, LEAST);
    assert_eq!(saved.seats(), seats);
    assert_eq!(
        saved.messages,
        game.state.read_game(&game.id).await.unwrap().messages
    );
    assert_eq!(saved.messages.len(), 2);

    // Carol's invitation is the one she had.
    accepted(
        send_accept(
            build_router(game.state.clone()),
            &game.carol.session_token,
            &game.id,
            2,
        )
        .await,
    )
    .await;
    accepted(game.send(&game.alice, M::Start).await).await;
}

#[tokio::test]
async fn a_change_that_is_not_saved_leaves_the_game_and_its_chat_as_they_were() {
    let game = waiting().await;
    let before = game.version().await;
    for message in [to_edition("german"), to_limit(LEAST), M::CallOff] {
        fail_next_saves(&game.state, [broken()]);
        let answer = game.send(&game.alice, message).await;
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        let held = game.state.read_game(&game.id).await.unwrap();
        assert_eq!(held.version(), before);
        assert_eq!(held.status, api::GameStatus::Waiting);
        assert!(held.messages.is_empty());
        drop(held);
        assert!(game.listed(&game.alice).await.is_some());
    }
}

/// The start, an accept and a change of terms, in each order: whichever comes
/// second finds what the first left.
#[tokio::test]
async fn a_change_of_terms_beside_a_start_or_an_accept_is_whole_in_either_order() {
    // The accept came after the change, and stands.
    let game = waiting().await;
    accepted(game.send(&game.alice, to_edition("german")).await).await;
    let accept = send_accept(
        build_router(game.state.clone()),
        &game.carol.session_token,
        &game.id,
        2,
    );
    let answer = accepted(accept.await).await;
    assert_eq!(answer.game.variant, "german");

    // The change came first: the game that starts is in the new edition.
    accepted(game.send(&game.alice, to_limit(LEAST)).await).await;
    let started = accepted(game.send(&game.alice, M::Start).await).await.game;
    assert_eq!(started.status, api::GameStatus::Active);
    assert_eq!(started.variant, "german");
    assert_eq!(started.move_time_limit_seconds, LEAST);

    // The start came first: the change is too late, and so is a call-off.
    for message in [to_edition("official"), to_limit(LEAST + 1), M::CallOff] {
        refused(
            game.send(&game.alice, message).await,
            400,
            Reason::GameNotWaiting,
        )
        .await;
    }
    let held = game.state.read_game(&game.id).await.unwrap();
    assert_eq!(held.variant, "german");
    assert_eq!(held.status, api::GameStatus::Active);
}

/// The clock runs by the limit the game was changed to, not the one it was
/// created with.
#[tokio::test]
async fn a_started_game_times_a_seat_out_at_the_limit_it_was_changed_to() {
    let created_with = api::settings::DEFAULT_MOVE_TIME_LIMIT_SECONDS;
    for (changed_to, elapsed, is_out) in [
        // Past the new limit, and well within the old one.
        (LEAST, LEAST + 60, true),
        (LEAST, LEAST - 60, false),
        // Past the old limit, and within the new one.
        (created_with * 2, created_with + 60, false),
    ] {
        let game = waiting().await;
        accepted(game.send(&game.alice, to_limit(changed_to)).await).await;
        accepted(game.send(&game.alice, M::SeatWithdrawn { seat: 2 }).await).await;
        accepted(game.send(&game.alice, M::Start).await).await;
        game.state
            .lock_game(&game.id)
            .await
            .unwrap()
            .turn_started_at = now_unix_seconds() - elapsed as i64;
        expire_overdue_turns(&game.state).await;
        let held = game.state.read_game(&game.id).await.unwrap();
        assert_eq!(
            held.seats()[0].has_left(),
            is_out,
            "{elapsed} s into a turn of {changed_to} s"
        );
    }
}

/// A call-off is one change: it ends the game, cancels what invited anybody,
/// and takes the game off the creator's list alone.
#[tokio::test]
async fn a_game_called_off_leaves_its_creators_list_and_its_invitees_and_stays_on_the_players() {
    let game = waiting().await;
    let rows = log_rows(&game.state, &game.id).await.len();
    let answer = accepted(game.send(&game.alice, M::CallOff).await).await;
    assert_eq!(answer.game.status, api::GameStatus::Aborted);

    let log = log_rows(&game.state, &game.id).await;
    assert_eq!(log.len(), rows + 1, "one change, one row");
    let last = log.last().unwrap();
    assert_eq!(last.0, "aborted");
    assert_eq!(last.1.as_deref(), Some(game.alice.player_id.as_str()));

    assert!(game.listed(&game.alice).await.is_none());
    assert!(game.listed(&game.carol).await.is_none(), "never joined");
    let bobs = game.listed(&game.bob).await.expect("he had joined");
    assert_eq!(bobs.status, api::GameStatus::Aborted);

    let app = || build_router(game.state.clone());
    for answer in [
        send_accept(app(), &game.carol.session_token, &game.id, 2).await,
        send_decline(app(), &game.carol.session_token, &game.id, 2).await,
    ] {
        refused(answer, 400, Reason::GameAborted).await;
    }
    accepted(game.send(&game.bob, M::Hide { seat: Some(1) }).await).await;
    assert!(game.listed(&game.bob).await.is_none());

    // Called off is over: nothing more ends it.
    for message in [M::CallOff, M::Abort] {
        refused(
            game.send(&game.alice, message).await,
            400,
            Reason::GameAlreadyEnded,
        )
        .await;
    }
}

#[tokio::test]
async fn an_emailed_link_to_a_game_called_off_says_so() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let carol = register_player(build_router(state.clone()), "Carol").await;
    let (id, _, link) = game_with_a_link(&state, &alice.session_token).await;
    accepted(send(&state, &alice.session_token, &id, M::CallOff).await).await;
    let answer = accept_link(&state, Some(&carol.session_token), &link).await;
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    let body: serde_json::Value = read_json(answer).await;
    assert_eq!(body["detail"], "This game was called off", "{body}");
}

/// GAME-11: an administrator ends a game not started and one in play, and the
/// creator keeps it on their list until they remove it.
#[tokio::test]
async fn a_game_an_administrator_ends_before_its_start_stays_with_its_creator() {
    let game = waiting().await;
    force_end(build_router(game.state.clone()), &game.id).await;
    let listed = game.listed(&game.alice).await.expect("still hers");
    assert_eq!(listed.status, api::GameStatus::Aborted);
    accepted(game.send(&game.alice, M::Hide { seat: None }).await).await;
    assert!(game.listed(&game.alice).await.is_none());
}
