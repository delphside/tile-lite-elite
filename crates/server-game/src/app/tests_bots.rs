//! The server's bots (71-06, *The model*): one bot for each engine seat of a
//! game under way, started where a change puts the game in play and for the
//! games loaded at start-up, seeing the game as a person in its seat would, and
//! able to move for its own seat alone. The permit and the time are tested in
//! `tests_engine_limit.rs`.

use super::tests::{create_test_state, test_database_url, wait_for_game};
use super::tests_game_lock::another_game;
use super::tests_send::*;
use super::*;
use game_wire::{GameLink, GameUpdate, SeatRack, SubmitError};

/// A game of a person (seat 0) and Greedy (seat 1), as the route makes it,
/// waiting; and the engine seat's id.
async fn waiting_with_greedy(state: &AppState, creator: &str) -> (String, SeatId, String) {
    let (created, token) = another_game(build_router(state.clone()), creator).await;
    let seat = {
        let game = state.read_game(&created.id).await.expect("the game exists");
        game.seats()
            .iter()
            .find(|seat| seat.kind == api::SeatKind::Engine)
            .expect("an engine seat")
            .id
    };
    (created.id, seat, token)
}

async fn start(state: &AppState, game_id: &str, token: &str) {
    let response = send_start(build_router(state.clone()), token, game_id).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_start_starts_one_bot_for_each_engine_seat_and_never_a_second() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, seat, token) = waiting_with_greedy(&state, "Ada").await;
    assert_eq!(state.bots.count(), 0, "a game not started has no bot");

    start(&state, &game_id, &token).await;
    assert!(state.bots.is_running(&game_id, seat));
    assert_eq!(state.bots.count(), 1);

    bots::ensure_bot(&state, &game_id, seat);
    bots::ensure_bot(&state, &game_id, seat);
    assert_eq!(state.bots.count(), 1, "one bot for one seat");
    // The set holds one key however many tasks share it, so what shows a
    // second bot is a second task: with no guard in `ensure_bot` two more are
    // spawned, and two bots for one seat would each answer a view and apply
    // a stale answer, since a message names no turn.
    assert_eq!(
        state.bots.spawned(),
        1,
        "the start's bot is the only one ever spawned for the seat"
    );
}

#[tokio::test]
async fn a_bot_ends_with_its_game_and_frees_its_seat() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, seat, token) = waiting_with_greedy(&state, "Bea").await;
    start(&state, &game_id, &token).await;
    assert!(state.bots.is_running(&game_id, seat));

    assert!(delete_game(&state, &game_id).await.unwrap());
    tokio::time::timeout(Duration::from_secs(60), async {
        while state.bots.is_running(&game_id, seat) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the bot ends when its game is deleted");
}

#[tokio::test]
async fn a_bot_ends_when_its_game_is_over() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, seat, token) = waiting_with_greedy(&state, "Cleo").await;
    start(&state, &game_id, &token).await;
    // The person resigns: the game is over, which is a change the bot is told of.
    game_service::submit(
        &state,
        &game_id,
        game_service::Submission::new(GameCommand::sent_by(
            crate::game_state::anyone(),
            GameMessage::Resign { seat: 0 },
        )),
    )
    .await
    .unwrap_or_else(|_| panic!("the person resigns"));
    wait_for_game(&state, &game_id, "the game is over", |game| {
        game.status != api::GameStatus::Active
    })
    .await;
    tokio::time::timeout(Duration::from_secs(60), async {
        while state.bots.is_running(&game_id, seat) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the bot ends when its game is over");
}

/// The games a server loads that are already under way get their bots, so an
/// engine already on turn is played.
#[tokio::test]
async fn the_server_starts_a_bot_for_each_game_it_loads_under_way() {
    let database_url = test_database_url();
    let first = create_test_state(&database_url).await;
    let (game_id, _, _) = waiting_with_greedy(&first, "Dot").await;
    {
        // Put in play with the engine on turn, as a restart finds a game.
        let mut game = first.lock_game(&game_id).await.expect("the game exists");
        game.put_in_play();
        game.current_seat = 1;
        let mut saved = GameSession::clone(&game);
        saved.set_unsaved(false);
        persistence::save_game_logged(&first.db, &saved, None)
            .await
            .expect("saved");
    }
    drop(first);

    let second = create_test_state(&database_url).await;
    assert_eq!(
        second.bots.count(),
        0,
        "nothing is started before the server says"
    );
    second.resume_bots().await;
    wait_for_game(&second, &game_id, "the engine has moved", |game| {
        game.moves.iter().any(|record| record.seat_number == 1)
    })
    .await;
}

#[tokio::test]
async fn a_bot_is_shown_its_own_rack_and_only_the_count_of_the_others() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, seat, token) = waiting_with_greedy(&state, "Eve").await;
    start(&state, &game_id, &token).await;

    let mut link = bots::InProcessLink::open(&state, &game_id, seat)
        .await
        .expect("an engine seat may watch its game");
    let GameUpdate::Game { view, .. } = link.on_event().await.expect("the opening view") else {
        panic!("a game's state");
    };
    let racks: Vec<(bool, SeatId)> = view
        .seats
        .iter()
        .map(|shown| match &shown.state {
            game_wire::SeatState::Playing { rack, .. } => {
                (matches!(rack, SeatRack::Visible(_)), shown.id)
            }
            other => panic!("a seat in play, not {other:?}"),
        })
        .collect();
    for (visible, id) in racks {
        assert_eq!(visible, id == seat, "only the bot's own rack is shown");
    }
}

#[tokio::test]
async fn a_bot_may_move_for_its_own_seat_alone_and_only_by_playing() {
    let state = create_test_state(&test_database_url()).await;
    let (game_id, seat, token) = waiting_with_greedy(&state, "Fay").await;
    start(&state, &game_id, &token).await;
    let link = bots::InProcessLink::open(&state, &game_id, seat)
        .await
        .expect("an engine seat may watch its game");
    let id = game_wire::GameId(game_id.clone());

    for message in [
        // The person's seat, which is not the bot's.
        GameMessage::Resign { seat: 0 },
        // Not a move at all.
        GameMessage::Abort,
        GameMessage::ChatPosted {
            body: "hi".to_string(),
        },
    ] {
        match link.submit(id.clone(), message.clone()).await {
            Err(SubmitError::Refused(error)) => {
                assert_eq!(error.reason, Some(Reason::NotYourSeat), "{message:?}");
            }
            other => panic!("{message:?} should be refused, got {other:?}"),
        }
    }
    let game = state.read_game(&game_id).await.expect("the game exists");
    assert_eq!(game.status, api::GameStatus::Active);
    assert!(game.moves.is_empty(), "nothing was applied");
}

/// A bot holding two seats plays each through its own link: the link of one
/// seat is refused a message for the other, though the account holds both
/// (`require_own_engine_seat` checks the seat, not only the account).
#[tokio::test]
async fn a_bots_link_for_one_seat_cannot_move_its_accounts_other_seat() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let creator = super::tests::register_player(app.clone(), "Gwen").await;
    let engine = |name: &str| api::CreateSeatRequest {
        kind: api::SeatKind::Engine,
        display_name: name.to_string(),
        engine_id: Some("greedy-v1".to_string()),
        claim: None,
    };
    let created: api::game::GameStateDto = super::tests::read_json(
        super::tests::send_json_auth(
            app.clone(),
            axum::http::Method::POST,
            "/games",
            Some(&creator.session_token),
            &api::CreateGameRequest {
                seats: vec![
                    api::CreateSeatRequest {
                        kind: api::SeatKind::Human,
                        display_name: "Gwen".to_string(),
                        engine_id: None,
                        claim: Some(api::SeatClaim::Creator),
                    },
                    engine("Greedy A"),
                    engine("Greedy B"),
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
    start(&state, &created.id, &creator.session_token).await;
    let (first, second_number) = {
        let game = state.read_game(&created.id).await.expect("the game exists");
        let engines: Vec<_> = game
            .seats()
            .iter()
            .filter(|seat| seat.kind == api::SeatKind::Engine)
            .collect();
        assert_eq!(engines[0].holder(), engines[1].holder(), "one account");
        (engines[0].id, engines[1].number)
    };
    let link = bots::InProcessLink::open(&state, &created.id, first)
        .await
        .expect("an engine seat may watch its game");
    match link
        .submit(
            game_wire::GameId(created.id.clone()),
            GameMessage::Resign {
                seat: second_number,
            },
        )
        .await
    {
        Err(SubmitError::Refused(error)) => {
            assert_eq!(error.reason, Some(Reason::NotYourSeat));
        }
        other => panic!("the other seat's resignation should be refused, got {other:?}"),
    }
    let game = state.read_game(&created.id).await.expect("the game exists");
    assert!(
        game.seats().iter().all(|seat| !seat.has_left()),
        "no seat resigned"
    );
}
