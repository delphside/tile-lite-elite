//! WP A's acceptance, the second half (#268 *#71 WP A: Core Game Lifecycle*,
//! 71-test-wp-a, *Its acceptance* from the reconnect on): the lifecycle across
//! the Game service, the routes and the streams, one test for each box whose
//! words no other test said whole.
//!
//! Each test is written from its box's words and the rule it cites, not from
//! the code; its doc comment names the box. A test of one `apply` arm or of one
//! rule over a game's state is in `game_state/`, beside the code.

use super::tests::{
    create_test_state, create_two_human_game, loopback_peer, read_json, register_player,
    send_admin, send_empty_auth, send_json_auth, start_capturing_log_on_this_thread,
    test_database_url,
};
use super::tests_game_service::{
    ALICE, BOB, from, log, started_game, subscribed, version_of, waiting_game,
};
use super::tests_messages::{
    accept_link, alices_open_game, create, decline_link, game_with_a_link, human, invitation_of,
    log_rows, rack_of, seat, seat_id, send,
};
use super::tests_send::*;
use super::*;
use api::game::{GameEventDto, GameMessageDto as M, NewSeatDto, SeatStateDto};
use api::{CreateGameRequest, CreateSeatRequest, SeatClaim};
use axum::http::Method;
use game_wire::GameUpdate;
use rules_shared::{Letter, MoveGenerator, RulesEngine, Tile};

/// Seat `seat` holds exactly these tiles, and the bag these.
async fn deal(state: &AppState, game_id: &str, seat: usize, letters: &[char], bag: usize) {
    let mut held = state.lock_game(game_id).await.expect("the game exists");
    held.seats_mut()[seat].set_rack(rack_of(letters));
    *held.bag_mut() = vec![Tile::Letter(Letter::from('X')); bag];
}

/// An opening word the rules engine finds for the seat's rack as it now is.
async fn opening_for(state: &AppState, game_id: &str, seat: usize) -> rules_shared::MoveCandidate {
    let game = state.read_game(game_id).await.expect("the game exists");
    let engine = RulesEngine {
        rules: &game.rules,
        dictionary: rules_shared::dictionary_by_name(&game.rules.language)
            .expect("the game's dictionary"),
    };
    engine
        .enumerate_legal_moves(game.state(), &game.seats()[seat].rack())
        .next()
        .expect("the rack opens")
}

/// The one update that is waiting, as a state and the event that made it.
async fn the_one_update(
    updates: &mut super::events::GameUpdates,
) -> (game_wire::GameView, Option<GameEventDto>) {
    let mut told = published(updates).await;
    assert_eq!(told.len(), 1, "one change, one update: {told:?}");
    match told.remove(0) {
        GameUpdate::Game { view, because } => (view, because),
        other => panic!("a game's state, not {other:?}"),
    }
}

/// Box 37: a reconnect yields the game's current view, with no `because`
/// (#142). The first connection is told each change with its event, and a
/// connection made after them is told the game as it now is and no event, though
/// the channel still holds the last change's.
#[tokio::test]
async fn a_reconnect_is_given_the_current_view_with_no_because() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    let mut first = subscribed(&state, &id).await;
    for (who, seat) in [(ALICE, 0), (BOB, 1)] {
        submit(&state, &id, from(who, GameMessage::Pass { seat }))
            .await
            .expect("a pass");
        // Read after each: a state skipped loses its event (71-06).
        let (_, because) = the_one_update(&mut first).await;
        assert!(
            matches!(because, Some(GameEventDto::Passed { .. })),
            "the connection that stayed is told why: {because:?}"
        );
    }

    let version = version_of(&state, &id).await;
    let mut again = super::events::updates_for(&state, &id, &PlayerId(BOB.to_string()))
        .await
        .expect("a reconnect is allowed");
    match again.next().await {
        Some(GameUpdate::Game { view, because }) => {
            assert_eq!(view.version, version, "the game as it now is");
            assert_eq!(because, None, "and no event: there is nothing to classify");
        }
        other => panic!("a game's state, not {other:?}"),
    }
}

/// Box 39: each published state's `because` is board for a placement,
/// periphery for a chat and game for the rest (71-03, *Three categories of
/// change*), whichever message made it.
#[tokio::test]
async fn each_published_because_is_board_for_a_placement_periphery_for_a_chat_and_game_for_the_rest()
 {
    use api::game::ChangeCategory::{Board, Game, Periphery};
    let state = create_test_state(&test_database_url()).await;
    let id = waiting_game(&state).await;
    let mut events = subscribed(&state, &id).await;
    let mut seen = Vec::new();
    let messages: Vec<(&str, Submission)> = vec![
        ("a keep", from(ALICE, GameMessage::KeepRequested)),
        (
            "a swap",
            from(
                ALICE,
                GameMessage::SeatsSwapped {
                    a: game_wire::SeatId(0),
                    b: game_wire::SeatId(1),
                },
            ),
        ),
        (
            "a swap back",
            from(
                ALICE,
                GameMessage::SeatsSwapped {
                    a: game_wire::SeatId(0),
                    b: game_wire::SeatId(1),
                },
            ),
        ),
        ("the start", from(ALICE, GameMessage::Start)),
    ];
    for (what, message) in messages {
        submit(&state, &id, message).await.expect(what);
        let (_, because) = the_one_update(&mut events).await;
        seen.push((what, because.expect(what).category()));
    }
    deal(&state, &id, 0, &['A', 'T'], 20).await;
    let candidate = opening_for(&state, &id, 0).await;

    let (alice, bob) = (ALICE, BOB);
    let plays: Vec<(&str, Submission)> = vec![
        (
            "a placement",
            from(alice, GameMessage::Place { seat: 0, candidate }),
        ),
        (
            "a chat",
            from(bob, GameMessage::ChatPosted { body: "hi".into() }),
        ),
        ("a pass", from(bob, GameMessage::Pass { seat: 1 })),
    ];
    for (what, message) in plays {
        submit(&state, &id, message).await.expect(what);
        let (_, because) = the_one_update(&mut events).await;
        seen.push((what, because.expect(what).category()));
    }
    // An exchange by Alice, who drew two X from the bag, and Bob's resignation.
    submit(
        &state,
        &id,
        from(
            ALICE,
            GameMessage::Exchange {
                seat: 0,
                tiles: vec![Tile::Letter(Letter::from('X'))],
            },
        ),
    )
    .await
    .expect("an exchange");
    let (_, because) = the_one_update(&mut events).await;
    seen.push(("an exchange", because.expect("an event").category()));
    submit(&state, &id, from(BOB, GameMessage::Resign { seat: 1 }))
        .await
        .expect("a resignation");
    let (_, because) = the_one_update(&mut events).await;
    seen.push(("a resignation", because.expect("an event").category()));

    let wanted = |what: &str| match what {
        "a placement" => Board,
        "a chat" => Periphery,
        _ => Game,
    };
    for (what, category) in seen {
        assert_eq!(category, wanted(what), "{what}");
    }
}

/// Box 40: an illegal exchange and a placement out of turn are each refused
/// with the racks, the bag, `version`, `turn` and the log unchanged and nothing
/// published, and the same seat's legal move then applies.
#[tokio::test]
async fn a_refused_exchange_and_a_placement_out_of_turn_leave_the_game_exactly_as_it_was() {
    let state = create_test_state(&test_database_url()).await;
    let id = started_game(&state).await;
    deal(&state, &id, 0, &['A', 'T'], 2).await;
    {
        let mut held = state.lock_game(&id).await.unwrap();
        held.seats_mut()[1].set_rack(rack_of(&['A', 'T']));
    }
    let bobs_word = opening_for(&state, &id, 1).await;
    let mut events = subscribed(&state, &id).await;

    let picture = |state: AppState, id: String| async move {
        let game = state.read_game(&id).await.unwrap();
        (
            game.seats()
                .iter()
                .map(|seat| seat.rack())
                .collect::<Vec<_>>(),
            game.bag().to_vec(),
            game.version(),
            game.turn(),
            game.current_seat,
            game.moves.len(),
            log(&state, &id).await.len(),
        )
    };
    let before = picture(state.clone(), id.clone()).await;

    let refusals: Vec<(&str, Submission, ApplyError)> = vec![
        (
            "a placement out of turn",
            from(
                BOB,
                GameMessage::Place {
                    seat: 1,
                    candidate: bobs_word.clone(),
                },
            ),
            ApplyError::NotYourTurn { seat: 1 },
        ),
        (
            "an exchange of a tile the seat does not hold",
            from(
                ALICE,
                GameMessage::Exchange {
                    seat: 0,
                    tiles: vec![Tile::Letter(Letter::from('Z'))],
                },
            ),
            ApplyError::TilesNotInRack,
        ),
        (
            "an exchange of one tile held and one not, which takes neither",
            from(
                ALICE,
                GameMessage::Exchange {
                    seat: 0,
                    tiles: vec![
                        Tile::Letter(Letter::from('A')),
                        Tile::Letter(Letter::from('Z')),
                    ],
                },
            ),
            ApplyError::TilesNotInRack,
        ),
        (
            "an exchange for more tiles than the bag holds",
            from(
                ALICE,
                GameMessage::Exchange {
                    seat: 0,
                    tiles: vec![
                        Tile::Letter(Letter::from('A')),
                        Tile::Letter(Letter::from('T')),
                        Tile::Letter(Letter::from('Z')),
                    ],
                },
            ),
            ApplyError::BagTooSmall,
        ),
    ];
    for (what, message, why) in refusals {
        match submit(&state, &id, message).await {
            Err(SubmitError::Refused(error)) => assert_eq!(error, why, "{what}"),
            Ok(_) => panic!("{what} was applied"),
            Err(other) => panic!("{what}: {other:?}"),
        }
        assert_eq!(
            picture(state.clone(), id.clone()).await,
            before,
            "{what} changes nothing"
        );
        assert!(
            published(&mut events).await.is_empty(),
            "{what} publishes nothing"
        );
    }

    // The same seats' legal moves then apply: Alice exchanges a tile she holds,
    // and Bob's word, refused out of turn, is played on his own turn.
    submit(
        &state,
        &id,
        from(
            ALICE,
            GameMessage::Exchange {
                seat: 0,
                tiles: vec![Tile::Letter(Letter::from('A'))],
            },
        ),
    )
    .await
    .expect("Alice's legal exchange applies");
    assert_eq!(published(&mut events).await.len(), 1);
    submit(
        &state,
        &id,
        from(
            BOB,
            GameMessage::Place {
                seat: 1,
                candidate: bobs_word,
            },
        ),
    )
    .await
    .expect("Bob's word applies on his turn");
    assert_eq!(published(&mut events).await.len(), 1);
    assert_eq!(version_of(&state, &id).await, before.2 + 2);
}

/// Box 41: an administrator's abort and a sweep's deletion publish through the same path as
/// a request: subscribers to the game are told the new state, or `GameRemoved`
/// and their stream ends. (A timeout's is
/// `tests_account_lifecycle::a_timeout_announces_a_finish_only_when_the_game_finishes`.)
#[tokio::test]
async fn an_admin_abort_and_a_sweeps_deletion_reach_the_subscribers_as_a_request_does() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let game = create_two_human_game(app.clone()).await;
    let (alice, bob) = (&game.alice, &game.bob);
    let mut for_alice = watch(&state, &game.game.id, alice).await;
    let mut for_bob = watch(&state, &game.game.id, bob).await;

    let ended = send_admin::<()>(
        app.clone(),
        Method::POST,
        &format!("/admin/games/{}/force-end", game.game.id),
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(ended.status(), StatusCode::OK);
    for updates in [&mut for_alice, &mut for_bob] {
        let (view, because) = the_one_update(updates).await;
        assert_eq!(view.status, game_wire::GameStatus::Aborted);
        assert!(
            matches!(because, Some(GameEventDto::Aborted)),
            "told what ended it: {because:?}"
        );
    }

    // The retention sweep finds it eight days over, and deletes it.
    let eight_days_ago = now_unix_seconds() - 8 * 24 * 60 * 60;
    sqlx::query("update games set ended_at = ?1 where id = ?2")
        .bind(eight_days_ago)
        .bind(&game.game.id)
        .execute(&state.db)
        .await
        .expect("the age is set");
    expire_old_terminal_games(&state).await;
    for updates in [&mut for_alice, &mut for_bob] {
        assert_eq!(
            updates.next().await,
            Some(GameUpdate::GameRemoved(game_wire::GameId(
                game.game.id.clone()
            )))
        );
        assert_eq!(updates.next().await, None, "and the stream is closed");
    }
    assert!(state.read_game(&game.game.id).await.is_none());
}

// ---- creating a game, and the seats of one --------------------------------------

async fn create_request(state: &AppState, token: &str, seats: Vec<CreateSeatRequest>) -> Answer {
    create_and_perhaps_start(state, token, seats, false).await
}

async fn create_and_perhaps_start(
    state: &AppState,
    token: &str,
    seats: Vec<CreateSeatRequest>,
    start: bool,
) -> Answer {
    send_json_auth(
        build_router(state.clone()),
        Method::POST,
        "/games",
        Some(token),
        &CreateGameRequest {
            seats,
            seed: Some(5),
            variant: None,
            language: None,
            board_layout: None,
            move_time_limit_seconds: None,
            start,
        },
    )
    .await
}

/// Asks until there is an answer, for up to a minute.
async fn eventually<T, F: Future<Output = Option<T>>>(ask: impl Fn() -> F) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if let Some(answer) = ask().await {
                break answer;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("it happens within a minute")
}

async fn games_in_the_database(state: &AppState) -> Vec<String> {
    persistence::list_game_ids(&state.db)
        .await
        .expect("the games are listed")
}

fn named(name: &str) -> SeatClaim {
    SeatClaim::Named {
        display_name: name.to_string(),
    }
}

fn bot() -> CreateSeatRequest {
    CreateSeatRequest {
        kind: api::SeatKind::Engine,
        display_name: "Greedy".to_string(),
        engine_id: Some("greedy-v1".to_string()),
        claim: None,
    }
}

/// How many emails the log shows were sent to this address.
fn mails_to(log: &super::tests::LogCapture, address: &str) -> usize {
    log.text()
        .lines()
        .filter(|line| line.contains("email not sent") && line.contains(address))
        .count()
}

/// U11, GAME-3 at creation and at the start: a create with no seat is refused
/// and creates nothing; one seat of any kind is enough, and sends the invitation
/// it asks for; and the game starts only once two seats are held, however it
/// came to have one.
#[tokio::test]
async fn a_create_with_no_seat_is_refused_and_one_seat_is_enough_until_the_start() {
    let log = start_capturing_log_on_this_thread();
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let token = &alice.session_token;

    let refusal = refused(
        create_request(&state, token, vec![]).await,
        400,
        Reason::TooFewSeats,
    )
    .await;
    assert_eq!(refusal.sentence(), "A new game needs at least one seat");
    assert!(games_in_the_database(&state).await.is_empty());
    assert!(state.games.read().await.is_empty());
    let listed: Vec<api::game::GameSummaryDto> = read_json(
        send_empty_auth(
            build_router(state.clone()),
            Method::GET,
            "/games",
            Some(token),
        )
        .await,
    )
    .await;
    assert!(listed.is_empty());

    let email = SeatClaim::Email {
        email: "carol@example.com".to_string(),
    };
    for (what, only, invitations) in [
        ("the creator's own", human("Alice", SeatClaim::Creator), 0),
        ("a bot's", bot(), 0),
        ("by name", human("Bob", named("Bob")), 1),
        ("by email", human("carol", email), 1),
        ("open", human("Open seat", SeatClaim::Open), 1),
    ] {
        let game_id = create(&state, token, vec![only]).await;
        let sent = persistence::get_invitations_for_game(&state.db, &game_id)
            .await
            .unwrap();
        assert_eq!(sent.len(), invitations, "{what}");
        let start = || async { send(&state, token, &game_id, M::Start).await };
        if invitations == 1 {
            refused(start().await, 400, Reason::TooFewSeats).await;
            if what == "by email" {
                assert_eq!(mails_to(&log, "carol@example.com"), 1);
                let seat = seat_id(&state, &game_id, 0).await;
                let link = invitation_of(&state, &game_id, seat).await;
                let taken = accept_link(&state, Some(&bob.session_token), &link).await;
                assert_eq!(taken.status(), StatusCode::OK);
            } else {
                let seat = seat_id(&state, &game_id, 0).await;
                let accept = M::InvitationAccepted { seat };
                accepted(send(&state, &bob.session_token, &game_id, accept).await).await;
            }
        }
        refused(start().await, 400, Reason::TooFewSeats).await;

        // Up to two and back to one, which is no better than starting there.
        let add_own = || M::SeatAdded {
            seat: NewSeatDto::Own,
        };
        accepted(send(&state, token, &game_id, add_own()).await).await;
        let seat = seat_id(&state, &game_id, 1).await;
        let withdraw = M::SeatWithdrawn { seat };
        accepted(send(&state, token, &game_id, withdraw).await).await;
        refused(start().await, 400, Reason::TooFewSeats).await;

        accepted(send(&state, token, &game_id, add_own()).await).await;
        accepted(start().await).await;
    }
}

/// U15, 71-07 *Setting up a game*: a create that also starts does both or
/// neither. Refused by either of the start's rules, or not saved, it leaves no
/// game, no invitation and no event behind. Accepted, the answer is a game in
/// play whose log holds the creation and then the start, and a bot whose turn it
/// is plays with nobody sending the game anything more.
#[tokio::test]
async fn a_create_that_starts_saves_a_started_game_or_none() {
    let log = start_capturing_log_on_this_thread();
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    register_player(build_router(state.clone()), "Bob").await;
    let token = &alice.session_token;
    let own = || human("Alice", SeatClaim::Creator);
    let create_started = |seats| create_and_perhaps_start(&state, token, seats, true);
    let mails = mails_to(&log, "@example.com");
    let nothing_is_left = || async {
        assert!(games_in_the_database(&state).await.is_empty());
        assert!(state.games.read().await.is_empty());
        let rows: i64 = sqlx::query_scalar(
            "select (select count(*) from game_invitations) + (select count(*) from game_events)",
        )
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!(rows, 0, "invitations and events");
        assert_eq!(state.bots.count(), 0);
        assert_eq!(mails_to(&log, "@example.com"), mails);
    };

    let one_seat = create_started(vec![own()]).await;
    refused(one_seat, 400, Reason::TooFewSeats).await;
    nothing_is_left().await;

    let invited = vec![own(), bot(), human("Bob", named("Bob"))];
    refused(create_started(invited).await, 400, Reason::SeatsNotFilled).await;
    nothing_is_left().await;

    super::tests_game_service::fail_next_saves(&state, [sqlx::Error::RowNotFound]);
    let unsaved = create_started(vec![own(), bot()]).await;
    refused(unsaved, 503, Reason::ServiceBusy).await;
    nothing_is_left().await;

    let started: api::game::GameStateDto =
        read_json(create_started(vec![bot(), bot()]).await).await;
    assert_eq!(started.status, api::GameStatus::Active);
    // The bot whose turn it is plays.
    let logged = eventually(|| async {
        let events = super::tests_game_service::log(&state, &started.id).await;
        (events.len() > 2).then_some(events)
    })
    .await;
    let first: Vec<_> = logged[..2]
        .iter()
        .map(|row| (row.kind.as_str(), row.actor_id.as_deref()))
        .collect();
    let creator = Some(alice.player_id.as_str());
    assert_eq!(first, [("created", creator), ("started", creator)]);
    assert_eq!((logged[0].version, logged[1].version), (1, 2));
}

/// 71-07 *Setting up a game*: a create whose caller goes away once the game is
/// saved, as a page reloaded does, is finished all the same. The game is held,
/// its bots play and its invitations go out.
#[tokio::test]
async fn a_create_is_finished_though_its_caller_has_gone() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    register_player(build_router(state.clone()), "Bob").await;

    for (seats, start) in [
        (vec![bot(), bot()], true),
        (vec![bot(), human("Bob", named("Bob"))], false),
    ] {
        let before = games_in_the_database(&state).await;
        // The game is saved, and then waits here to be held.
        let held = state.games.write().await;
        let request = tokio::spawn({
            let (state, token) = (state.clone(), alice.session_token.clone());
            async move { create_and_perhaps_start(&state, &token, seats, start).await }
        });
        let game_id = eventually(|| async {
            let games = games_in_the_database(&state).await;
            games.into_iter().find(|game| !before.contains(game))
        })
        .await;
        request.abort();
        assert!(request.await.is_err(), "the request was dropped");
        drop(held);

        eventually(|| async {
            let done = if start {
                super::tests_game_service::log(&state, &game_id).await.len() > 2
            } else {
                let sent = persistence::get_invitations_for_game(&state.db, &game_id).await;
                sent.unwrap().len() == 1
            };
            (done && state.games.read().await.contains_key(&game_id)).then_some(())
        })
        .await;
    }
}

/// Box 43, GAME-9: a create or an added seat naming an account that does not
/// exist is refused and leaves no game or seat behind; naming an existing
/// account succeeds.
#[tokio::test]
async fn a_seat_naming_an_account_that_does_not_exist_is_refused_and_leaves_nothing_behind() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let token = &alice.session_token;

    // A create naming nobody leaves no game, however many seats came first.
    refused(
        create_request(
            &state,
            token,
            vec![
                human("Alice", SeatClaim::Creator),
                human("Bob", named("Bob")),
                human("Nobody", named("Nobody")),
            ],
        )
        .await,
        404,
        Reason::PlayerNotFound,
    )
    .await;
    assert!(games_in_the_database(&state).await.is_empty());
    assert!(state.games.read().await.is_empty());
    let rows: i64 = sqlx::query_scalar("select count(*) from game_invitations")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 0, "no invitation was written for the seats before it");

    // A seat added naming nobody leaves the game, its seats and its log as they
    // were.
    let game_id = alices_open_game(&state, token).await;
    let (version, rows, seats) = (
        version_of(&state, &game_id).await,
        log_rows(&state, &game_id).await.len(),
        state.read_game(&game_id).await.unwrap().seats().len(),
    );
    let invitations = persistence::get_invitations_for_game(&state.db, &game_id)
        .await
        .unwrap()
        .len();
    refused(
        send(
            &state,
            token,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::ByName {
                    display_name: "Nobody".to_string(),
                },
            },
        )
        .await,
        404,
        Reason::PlayerNotFound,
    )
    .await;
    assert_eq!(version_of(&state, &game_id).await, version);
    assert_eq!(log_rows(&state, &game_id).await.len(), rows);
    assert_eq!(
        state.read_game(&game_id).await.unwrap().seats().len(),
        seats
    );
    assert_eq!(
        persistence::get_invitations_for_game(&state.db, &game_id)
            .await
            .unwrap()
            .len(),
        invitations
    );

    // An account that exists is named, in a create and in an added seat.
    let created = create_request(
        &state,
        token,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Bob", named("Bob")),
        ],
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let added = send(
        &state,
        token,
        &game_id,
        M::SeatAdded {
            seat: NewSeatDto::ByName {
                display_name: bob.display_name.clone(),
            },
        },
    )
    .await;
    assert_eq!(added.status(), StatusCode::OK);
    assert_eq!(
        state.read_game(&game_id).await.unwrap().seats().len(),
        seats + 1
    );
}

/// Box 45, GAME-9, one invitation for each seat: for an `Invited` seat of each
/// kind (by name, by email, open) no message changes its `Invitation` or its
/// invitation ID or gives it a second invitation: it keeps one
/// `game_invitations` row and one email is sent for it; an accept by link
/// answers that row and no other; `POST /games/{game_id}/invite` answers 404; and a new seat
/// for the same player or address, after a decline or alongside a seat still
/// `Invited`, is added with a new invitation ID and a second invitation sent,
/// while the first seat keeps its own.
#[tokio::test]
async fn a_seat_keeps_its_one_invitation_and_a_new_seat_for_the_same_player_has_its_own() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let dave = register_player(build_router(state.clone()), "Dave").await;
    let (a, b) = (&alice.session_token, &bob.session_token);
    let log = start_capturing_log_on_this_thread();

    let game_id = create(
        &state,
        a,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Bob", named("Bob")),
            human(
                "carol@example.com",
                SeatClaim::Email {
                    email: "carol@example.com".to_string(),
                },
            ),
            human("Open seat", SeatClaim::Open),
        ],
    )
    .await;
    let (by_name, by_email, open) = (
        seat_id(&state, &game_id, 1).await,
        seat_id(&state, &game_id, 2).await,
        seat_id(&state, &game_id, 3).await,
    );
    let rows_of = |seat: u32| {
        let (state, game_id) = (state.clone(), game_id.clone());
        async move {
            persistence::get_invitations_for_game(&state.db, &game_id)
                .await
                .unwrap()
                .into_iter()
                .filter(|row| row.seat_id.0 == seat)
                .map(|row| (row.id, row.status))
                .collect::<Vec<_>>()
        }
    };
    let invitation_of_seat = |seat: u32| {
        let (state, game_id) = (state.clone(), game_id.clone());
        async move {
            let game = state.read_game(&game_id).await.unwrap();
            game.seats()
                .iter()
                .find(|held| held.id.0 == seat)
                .map(|held| (held.invitation.clone(), held.pending_invitation().cloned()))
                .expect("the seat exists")
        }
    };
    let first = [
        (by_name, rows_of(by_name).await),
        (by_email, rows_of(by_email).await),
        (open, rows_of(open).await),
    ];
    let first_invitations = [
        invitation_of_seat(by_name).await,
        invitation_of_seat(by_email).await,
        invitation_of_seat(open).await,
    ];
    for (seat, rows) in &first {
        assert_eq!(rows.len(), 1, "seat {seat}: one row, as it was added");
    }
    assert_eq!(
        mails_to(&log, "bob@example.com"),
        1,
        "one for the named seat"
    );
    assert_eq!(
        mails_to(&log, "carol@example.com"),
        1,
        "one for the emailed"
    );

    // Messages that touch the game and the other seats, none of which may touch
    // an invitation: a chat, a keep, a swap, an added seat, a withdrawn one.
    accepted(send_chat(build_router(state.clone()), a, &game_id, "hello").await).await;
    accepted(send(&state, a, &game_id, M::KeepRequested).await).await;
    accepted(send_swap(build_router(state.clone()), a, &game_id, 1, 2).await).await;
    accepted(send_swap(build_router(state.clone()), a, &game_id, 1, 2).await).await;
    let extra = {
        let answer = accepted(
            send_add_seat(build_router(state.clone()), a, &game_id, NewSeatDto::Open).await,
        )
        .await;
        answer.game.seats.last().map(|seat| seat.id).unwrap()
    };
    accepted(send_withdraw(build_router(state.clone()), a, &game_id, extra).await).await;
    // And a seat of the same player's, answered, is not the other's.
    for (seat, rows) in &first {
        assert_eq!(
            &rows_of(*seat).await,
            rows,
            "seat {seat}: its row is as it was"
        );
    }
    for (index, seat) in [by_name, by_email, open].into_iter().enumerate() {
        assert_eq!(
            invitation_of_seat(seat).await,
            first_invitations[index],
            "seat {seat}: its invitation and its ID are as they were"
        );
    }
    assert_eq!(mails_to(&log, "bob@example.com"), 1, "no second email");
    assert_eq!(mails_to(&log, "carol@example.com"), 1, "no second email");
    // A new seat for the same address, alongside the seat still invited and then
    // after a decline: its own ID and its own email each time; the first keeps
    // its own.
    let seat_for_carol = || async {
        let new_seat = NewSeatDto::ByEmail {
            email: "carol@example.com".to_string(),
        };
        let app = build_router(state.clone());
        let answer = accepted(send_add_seat(app, a, &game_id, new_seat).await).await;
        answer.game.seats.last().map(|seat| seat.id).unwrap()
    };
    let second_email = seat_for_carol().await;
    let second_link = invitation_of(&state, &game_id, second_email).await;
    assert_ne!(second_link, first[1].1[0].0, "a new ID");
    assert_eq!(mails_to(&log, "carol@example.com"), 2, "alongside");
    let declined = send_decline_by_link(build_router(state.clone()), None, &second_link).await;
    assert_eq!(declined.status(), StatusCode::NO_CONTENT);
    let third_email = seat_for_carol().await;
    let third_link = invitation_of(&state, &game_id, third_email).await;
    assert!(![&first[1].1[0].0, &second_link].contains(&&third_link));
    assert_eq!(mails_to(&log, "carol@example.com"), 3, "after a decline");
    assert_eq!(
        rows_of(by_email).await,
        first[1].1,
        "the first keeps its own"
    );
    assert_eq!(rows_of(second_email).await.len(), 1);
    // An answer by link fills its own seat, on the row it was sent under.
    let link = invitation_of(&state, &game_id, by_email).await;
    let answer = accept_link(&state, Some(&dave.session_token), &link).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        rows_of(by_email).await,
        vec![(link.clone(), "accepted".to_string())]
    );
    for (seat, rows) in &first {
        if *seat != by_email {
            assert_eq!(&rows_of(*seat).await, rows, "seat {seat}: untouched");
        }
    }
    let game = state.read_game(&game_id).await.unwrap();
    let filled = game.seats().iter().find(|held| held.id.0 == by_email);
    assert_eq!(filled.unwrap().invitation, first_invitations[1].0);
    drop(game);

    // The old route is gone.
    let invite = send_json_auth(
        build_router(state.clone()),
        Method::POST,
        &format!("/games/{game_id}/invite"),
        Some(a),
        &serde_json::json!({ "display_name": "Bob" }),
    )
    .await;
    assert_eq!(invite.status(), StatusCode::NOT_FOUND);

    // A new seat for the same player, alongside the seat still invited: its own
    // ID and its own email; the first keeps its own.
    let again = accepted(
        send_add_seat(
            build_router(state.clone()),
            a,
            &game_id,
            NewSeatDto::ByName {
                display_name: "Bob".to_string(),
            },
        )
        .await,
    )
    .await;
    let second = again.game.seats.last().map(|seat| seat.id).unwrap();
    assert_ne!(second, by_name);
    assert_eq!(rows_of(second).await.len(), 1);
    assert_ne!(rows_of(second).await[0].0, first[0].1[0].0, "a new ID");
    assert_eq!(
        rows_of(by_name).await,
        first[0].1,
        "the first keeps its own"
    );
    assert_eq!(mails_to(&log, "bob@example.com"), 2, "a second invitation");

    // After a decline, and again for the address, after an accept.
    accepted(send_decline(build_router(state.clone()), b, &game_id, by_name).await).await;
    let third = accepted(
        send_add_seat(
            build_router(state.clone()),
            a,
            &game_id,
            NewSeatDto::ByName {
                display_name: "Bob".to_string(),
            },
        )
        .await,
    )
    .await
    .game
    .seats
    .last()
    .map(|seat| seat.id)
    .unwrap();
    assert!(![by_name, second].contains(&third));
    assert_eq!(mails_to(&log, "bob@example.com"), 3);
    let mut ids = Vec::new();
    for seat in [by_name, second, third] {
        ids.extend(rows_of(seat).await.into_iter().map(|row| row.0));
    }
    ids.sort();
    ids.dedup();
    assert_eq!(
        ids.len(),
        3,
        "three seats for one player, three invitations"
    );
    let again_email = accepted(
        send_add_seat(
            build_router(state.clone()),
            a,
            &game_id,
            NewSeatDto::ByEmail {
                email: "carol@example.com".to_string(),
            },
        )
        .await,
    )
    .await
    .game
    .seats
    .last()
    .map(|seat| seat.id)
    .unwrap();
    assert_ne!(rows_of(again_email).await[0].0, first[1].1[0].0);
    assert_eq!(
        rows_of(by_email).await,
        vec![(link.clone(), "accepted".to_string())],
        "the first keeps its own"
    );
    assert_eq!(mails_to(&log, "carol@example.com"), 4);
}

async fn ok(what: &str, response: Answer) -> api::game::AcceptedDto {
    let status = response.status();
    let text = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{what}: {}",
        String::from_utf8_lossy(&text)
    );
    serde_json::from_slice(&text).expect("an accepted message")
}

fn json_of<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("it serialises")
}

async fn last_activity(state: &AppState, game_id: &str) -> i64 {
    sqlx::query_scalar("select last_activity_at from games where id = ?1")
        .bind(game_id)
        .fetch_one(&state.db)
        .await
        .expect("the game has its activity")
}

/// Box 46's and box 64's second halves, over HTTP: a second start and a keep on
/// a game `Active` or `Finished` answer 200 with the game and the informing
/// reason `GameAlreadyStarted`, and move neither `version` nor
/// `last_activity_at`, write no log row and publish nothing.
#[tokio::test]
async fn a_start_and_a_keep_on_a_game_active_or_finished_answer_the_game_and_change_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let game = create_two_human_game(app.clone()).await;
    let (id, alice, bob) = (&game.game.id, &game.alice, &game.bob);
    let mut told = watch(&state, id, alice).await;

    for stage in ["Active", "Finished"] {
        if stage == "Finished" {
            accepted(send_resign(app.clone(), &bob.session_token, id, 1).await).await;
            assert_eq!(published(&mut told).await.len(), 1, "the resignation");
        }
        let (version, rows, activity) = (
            version_of(&state, id).await,
            log_rows(&state, id).await.len(),
            last_activity(&state, id).await,
        );
        for message in [M::Start, M::KeepRequested] {
            let answer = accepted(send(&state, &alice.session_token, id, message).await).await;
            assert_eq!(
                answer.reason,
                Some(api::game::InfoReason::GameAlreadyStarted)
            );
            assert_eq!(answer.game.version, version, "{stage}");
        }
        assert_eq!(version_of(&state, id).await, version);
        assert_eq!(log_rows(&state, id).await.len(), rows, "{stage}: no row");
        assert_eq!(last_activity(&state, id).await, activity, "{stage}");
        assert!(
            published(&mut told).await.is_empty(),
            "{stage}: nothing told"
        );
    }
}

/// Box 48, GAME-8: a creator holding no seat adds, withdraws, swaps, starts,
/// force-resigns, keeps, chats and aborts, and the view shows the creator to the
/// players.
#[tokio::test]
async fn a_creator_holding_no_seat_runs_the_game_and_is_shown_to_the_players() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let zed = register_player(app(), "Zed").await;
    let bob = register_player(app(), "Bob").await;
    let cat = register_player(app(), "Cat").await;
    let dan = register_player(app(), "Dan").await;
    let z = &zed.session_token;
    let game_id = create(
        &state,
        z,
        vec![human("Bob", named("Bob")), human("Cat", named("Cat"))],
    )
    .await;
    let seats = state.read_game(&game_id).await.unwrap().seats().len();
    assert_eq!(seats, 2, "the creator took none");

    // Adds a seat, swaps two, withdraws the one nobody wants, keeps; chats once
    // the view has been read, as a chat would show the creator by itself.
    let open = accepted(send_add_seat(app(), z, &game_id, NewSeatDto::Open).await)
        .await
        .game
        .seats
        .last()
        .map(|seat| seat.id)
        .unwrap();
    let extra = accepted(send_add_seat(app(), z, &game_id, NewSeatDto::Open).await)
        .await
        .game
        .seats
        .last()
        .map(|seat| seat.id)
        .unwrap();
    ok("swap", send_swap(app(), z, &game_id, 0, open).await).await;
    ok("withdraw", send_withdraw(app(), z, &game_id, extra).await).await;
    ok("keep", send(&state, z, &game_id, M::KeepRequested).await).await;
    // Bob's seat and Cat's, by the ids they were created with (0 and 1).
    for (who, seat) in [(&bob, 0), (&cat, 1)] {
        ok(
            "accept",
            send_accept(app(), &who.session_token, &game_id, seat).await,
        )
        .await;
    }
    ok(
        "take the open seat",
        send_accept(app(), &dan.session_token, &game_id, open).await,
    )
    .await;

    // The players see who made the game.
    let seen: api::game::GameStateDto = read_json(
        send_empty_auth(
            app(),
            Method::GET,
            &format!("/games/{game_id}"),
            Some(&bob.session_token),
        )
        .await,
    )
    .await;
    assert_eq!(seen.creator_player_id, zed.player_id);
    assert!(
        seen.players
            .iter()
            .any(|player| player.id == zed.player_id && player.display_name == "Zed"),
        "the view names the creator: {:?}",
        seen.players
    );
    assert!(
        seen.seats
            .iter()
            .all(|held| held.player_id.as_deref() != Some(&zed.player_id))
    );

    ok("chat", send_chat(app(), z, &game_id, "welcome").await).await;
    ok("start", send_start(app(), z, &game_id).await).await;
    // Force-resigns one seat, and aborts what is left.
    let answer = accepted(send_force_resign(app(), z, &game_id, 2).await).await;
    assert_eq!(answer.game.status, api::GameStatus::Active);
    let answer = accepted(send_abort(app(), z, &game_id).await).await;
    assert_eq!(answer.game.status, api::GameStatus::Aborted);
    // And the creator's own changes are the log's, by their account.
    let log = log_rows(&state, &game_id).await;
    for kind in [
        "seat_added",
        "seats_swapped",
        "seat_withdrawn",
        "started",
        "force_resigned",
        "aborted",
    ] {
        let row = log
            .iter()
            .find(|row| row.0 == kind)
            .unwrap_or_else(|| panic!("{kind}"));
        assert_eq!(row.1.as_deref(), Some(zed.player_id.as_str()), "{kind}");
    }
}

/// Box 49, GAME-10 and INV-3: two players taking one open seat, or accepting by
/// one link, at once, exactly one is seated and the other is told it is no
/// longer available with nothing changed; a link accepted and declined at once
/// is answered once; a player already seated may take an open
/// seat.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_players_taking_one_seat_or_one_link_at_once_exactly_one_gets_it() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let bob = register_player(build_router(state.clone()), "Bob").await;
    let cat = register_player(build_router(state.clone()), "Cat").await;

    // An open seat, taken by Bob and Cat at the same moment.
    let game_id = alices_open_game(&state, &alice.session_token).await;
    let open = seat_id(&state, &game_id, 1).await;
    let before = version_of(&state, &game_id).await;
    let rows = log_rows(&state, &game_id).await.len();
    let (one, two) = tokio::join!(
        tokio::spawn({
            let (state, token, game_id) =
                (state.clone(), bob.session_token.clone(), game_id.clone());
            async move {
                send(
                    &state,
                    &token,
                    &game_id,
                    M::InvitationAccepted { seat: open },
                )
                .await
            }
        }),
        tokio::spawn({
            let (state, token, game_id) =
                (state.clone(), cat.session_token.clone(), game_id.clone());
            async move {
                send(
                    &state,
                    &token,
                    &game_id,
                    M::InvitationAccepted { seat: open },
                )
                .await
            }
        })
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    let (winner, loser) = match (one.status().as_u16(), two.status().as_u16()) {
        (200, 400) => ((&bob, one), two),
        (400, 200) => ((&cat, two), one),
        other => panic!("exactly one is seated, the other refused: {other:?}"),
    };
    let told: api::ApiError = read_json(loser).await;
    assert_eq!(told.reason, Some(Reason::InvitationNotAvailable));
    let seated = state.read_game(&game_id).await.unwrap();
    let held = seated
        .seats()
        .iter()
        .find(|held| held.id.0 == open)
        .unwrap();
    assert_eq!(held.holder(), Some(winner.0.player_id.as_str()));
    assert_eq!(seated.version(), before + 1, "one change, not two");
    drop(seated);
    assert_eq!(log_rows(&state, &game_id).await.len(), rows + 1);
    drop(winner.1);

    // One link, accepted by Bob and Cat at the same moment.
    let (linked, seat_of_link, link) = game_with_a_link(&state, &alice.session_token).await;
    let before = version_of(&state, &linked).await;
    let rows = log_rows(&state, &linked).await.len();
    let accepting = |token: &str| {
        let (state, token, link) = (state.clone(), token.to_string(), link.clone());
        tokio::spawn(async move { accept_link(&state, Some(&token), &link).await })
    };
    let (one, two) = tokio::join!(accepting(&bob.session_token), accepting(&cat.session_token));
    let (one, two) = (one.unwrap(), two.unwrap());
    let (winner, loser) = match (one.status().as_u16(), two.status().as_u16()) {
        (200, 400) => (&bob, two),
        (400, 200) => (&cat, one),
        other => panic!("one takes it, the other is refused: {other:?}"),
    };
    let told: api::ApiError = read_json(loser).await;
    assert_eq!(told.reason, Some(Reason::InvitationNotAvailable));
    let game = state.read_game(&linked).await.unwrap();
    let held = game
        .seats()
        .iter()
        .find(|held| held.id.0 == seat_of_link)
        .unwrap();
    assert_eq!(held.holder(), Some(winner.player_id.as_str()));
    assert_eq!(game.version(), before + 1);
    drop(game);
    assert_eq!(log_rows(&state, &linked).await.len(), rows + 1);

    // One link, accepted and declined at the same moment, over several games so
    // that neither always arrives first.
    for _ in 0..6 {
        let (linked, seat_of_link, link) = game_with_a_link(&state, &alice.session_token).await;
        let before = version_of(&state, &linked).await;
        let rows = log_rows(&state, &linked).await.len();
        let (one, two) = tokio::join!(
            tokio::spawn({
                let (state, token, link) = (state.clone(), bob.session_token.clone(), link.clone());
                async move { accept_link(&state, Some(&token), &link).await }
            }),
            tokio::spawn({
                let (state, link) = (state.clone(), link.clone());
                async move { decline_link(&state, None, &link).await }
            })
        );
        let (one, two) = (one.unwrap(), two.unwrap());
        let (holder, loser, status) = match (one.status().as_u16(), two.status().as_u16()) {
            (200, 400) => (Some(bob.player_id.as_str()), two, "accepted"),
            (400, 204) => (None, one, "rejected"),
            other => panic!("one answer wins, the other is refused: {other:?}"),
        };
        let told: api::ApiError = read_json(loser).await;
        assert_eq!(told.reason, Some(Reason::InvitationNotAvailable));
        let game = state.read_game(&linked).await.unwrap();
        let held = game
            .seats()
            .iter()
            .find(|held| held.id.0 == seat_of_link)
            .unwrap();
        assert_eq!(held.holder(), holder);
        assert_eq!(game.version(), before + 1);
        drop(game);
        assert_eq!(log_rows(&state, &linked).await.len(), rows + 1);
        let records = persistence::get_invitations_for_game(&state.db, &linked)
            .await
            .unwrap();
        assert_eq!(records[0].status, status);
    }

    // A player already seated in the game may take an open seat of it.
    let again = alices_open_game(&state, &alice.session_token).await;
    let open = seat_id(&state, &again, 1).await;
    let answer = accepted(
        send(
            &state,
            &alice.session_token,
            &again,
            M::InvitationAccepted { seat: open },
        )
        .await,
    )
    .await;
    assert_eq!(
        answer
            .game
            .seats
            .iter()
            .filter(|held| held.player_id.as_deref() == Some(alice.player_id.as_str()))
            .count(),
        2,
        "Alice holds both seats"
    );
}

/// Box 50, GAME-4: a player holding two seats is told which seat is on turn,
/// and an invitation to each of them is answered separately.
#[tokio::test]
async fn a_player_holding_two_seats_is_told_which_is_on_turn_and_answers_each_invitation_alone() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let alice = register_player(app(), "Alice").await;
    let bob = register_player(app(), "Bob").await;
    let (a, b) = (&alice.session_token, &bob.session_token);

    // Two invitations to Bob in one game, answered one at a time.
    let game_id = create(
        &state,
        a,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Bob", named("Bob")),
            human("Bob", named("Bob")),
        ],
    )
    .await;
    let (first, second) = (
        seat_id(&state, &game_id, 1).await,
        seat_id(&state, &game_id, 2).await,
    );
    let answer = accepted(send_accept(app(), b, &game_id, first).await).await;
    assert!(matches!(
        seat(&answer.game, first).state,
        SeatStateDto::Claimed
    ));
    assert!(
        matches!(
            seat(&answer.game, second).state,
            SeatStateDto::Invited { .. }
        ),
        "accepting one leaves the other waiting"
    );
    let answer = accepted(send_decline(app(), b, &game_id, second).await).await;
    assert!(matches!(
        seat(&answer.game, first).state,
        SeatStateDto::Claimed
    ));
    assert!(matches!(
        seat(&answer.game, second).state,
        SeatStateDto::Declined { address: None }
    ));
    let rows = persistence::get_invitations_for_game(&state.db, &game_id)
        .await
        .unwrap();
    let status = |seat: u32| {
        rows.iter()
            .find(|row| row.seat_id.0 == seat)
            .unwrap()
            .status
            .clone()
    };
    assert_eq!(
        (status(first).as_str(), status(second).as_str()),
        ("accepted", "rejected")
    );

    // Bob holding two seats in a game under way: told which is on turn.
    let game_id = create(
        &state,
        a,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Open seat", SeatClaim::Open),
            human("Open seat", SeatClaim::Open),
        ],
    )
    .await;
    for number in [1, 2] {
        let seat = seat_id(&state, &game_id, number).await;
        accepted(send_accept(app(), b, &game_id, seat).await).await;
    }
    accepted(send_start(app(), a, &game_id).await).await;
    accepted(send_pass(app(), a, &game_id, 0).await).await;
    let view: api::game::GameStateDto =
        read_json(send_empty_auth(app(), Method::GET, &format!("/games/{game_id}"), Some(b)).await)
            .await;
    let bobs: Vec<_> = view
        .seats
        .iter()
        .filter(|held| held.player_id.as_deref() == Some(bob.player_id.as_str()))
        .collect();
    assert_eq!(bobs.len(), 2);
    assert!(
        bobs.iter().all(|held| held.rack.is_some()),
        "both racks are his"
    );
    let on_turn: Vec<u8> = bobs
        .iter()
        .filter(|held| held.number == view.current_seat)
        .map(|held| held.number)
        .collect();
    assert_eq!(
        on_turn,
        [1],
        "the view says which of his two seats is on turn"
    );
    // And he moves for the seat on turn alone.
    refused(
        send_pass(app(), b, &game_id, 2).await,
        400,
        Reason::NotYourTurn,
    )
    .await;
    accepted(send_pass(app(), b, &game_id, 1).await).await;
}

/// Box 52, INV-6, the last clause: inviting by email answers the same for an
/// unknown address, the creator's own and a seated player's.
#[tokio::test]
async fn inviting_by_email_answers_the_same_for_every_kind_of_address() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    let _bob = register_player(build_router(state.clone()), "Bob").await;
    let game_id = alices_open_game(&state, &alice.session_token).await;
    let seen_by_alice = |game: &api::game::GameStateDto| {
        let last = game.seats.last().unwrap();
        (
            last.player_id.clone(),
            last.rack.is_some(),
            last.score,
            last.state.clone(),
        )
    };

    let mut answers = Vec::new();
    for address in ["nobody@example.org", "alice@example.com", "bob@example.com"] {
        let response = send(
            &state,
            &alice.session_token,
            &game_id,
            M::SeatAdded {
                seat: NewSeatDto::ByEmail {
                    email: address.to_string(),
                },
            },
        )
        .await;
        let status = response.status();
        let answer: api::game::AcceptedDto = read_json(response).await;
        let (player, rack, score, state_of_seat) = seen_by_alice(&answer.game);
        // Whatever the answer is, it names no account for the address.
        match &state_of_seat {
            SeatStateDto::Invited {
                invitation:
                    api::game::InvitationDto::Email {
                        address: shown,
                        addressee_id,
                    },
            } => {
                assert_eq!(shown.as_deref(), Some(address));
                assert_eq!(addressee_id, &None, "{address}");
            }
            other => panic!("{address}: {other:?}"),
        }
        answers.push((status, answer.reason, player, rack, score));
    }
    assert!(
        answers.windows(2).all(|pair| pair[0] == pair[1]),
        "the three answers differ: {answers:?}"
    );
}

// ---- ratings ----------------------------------------------------------------------

/// A game of these players, the first its creator, every other invited by name
/// and accepted, started; seat ids and numbers are their positions.
async fn started_game_of(state: &AppState, names: &[&str]) -> (String, Vec<api::PlayerSessionDto>) {
    let mut players = Vec::new();
    for name in names {
        players.push(register_player(build_router(state.clone()), name).await);
    }
    let seats: Vec<CreateSeatRequest> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            human(
                name,
                if index == 0 {
                    SeatClaim::Creator
                } else {
                    named(name)
                },
            )
        })
        .collect();
    let game_id = create(state, &players[0].session_token, seats).await;
    for (index, player) in players.iter().enumerate().skip(1) {
        accepted(
            send_accept(
                build_router(state.clone()),
                &player.session_token,
                &game_id,
                index as u32,
            )
            .await,
        )
        .await;
    }
    accepted(
        send_start(
            build_router(state.clone()),
            &players[0].session_token,
            &game_id,
        )
        .await,
    )
    .await;
    (game_id, players)
}

/// Whoever is on turn passes, until the game is over (six scoreless turns).
async fn pass_until_over(state: &AppState, game_id: &str, players: &[api::PlayerSessionDto]) {
    for _ in 0..40 {
        let (status, seat) = {
            let game = state.read_game(game_id).await.expect("the game exists");
            (game.status, game.current_seat)
        };
        if status != api::GameStatus::Active {
            return;
        }
        accepted(
            send_pass(
                build_router(state.clone()),
                &players[seat as usize].session_token,
                game_id,
                seat,
            )
            .await,
        )
        .await;
    }
    panic!("the game did not end");
}

/// What the game did to each account's rating, by account.
async fn rating_changes(
    state: &AppState,
    game_id: &str,
    players: &[api::PlayerSessionDto],
) -> Vec<Option<f64>> {
    let rows = rating_rows(state, game_id).await;
    players
        .iter()
        .map(|player| {
            rows.iter()
                .find(|row| row.0 == player.player_id)
                .map(|row| row.2 - row.1)
        })
        .collect()
}

/// Box 55, RATE-2: in a three-seat game, a seat that resigned is ranked below
/// and rated against every seat that finished; in a four-seat game where two
/// resign and the earlier resigner holds the higher score, the later resigner
/// ranks above the earlier, and both rank below both seats that finished.
#[tokio::test]
async fn a_resigner_ranks_below_every_finisher_and_the_later_resigner_above_the_earlier() {
    let state = create_test_state(&test_database_url()).await;

    // Three seats: the second resigns off turn, the others play it out.
    let (id, players) = started_game_of(&state, &["R1", "R2", "R3"]).await;
    accepted(
        send_resign(
            build_router(state.clone()),
            &players[1].session_token,
            &id,
            1,
        )
        .await,
    )
    .await;
    assert_eq!(
        state.read_game(&id).await.unwrap().status,
        api::GameStatus::Active,
        "two seats are left playing"
    );
    // The two that are left hold the same tiles, so they finish level.
    deal(&state, &id, 0, &['A', 'B'], 20).await;
    deal(&state, &id, 2, &['A', 'B'], 20).await;
    pass_until_over(&state, &id, &players).await;
    let changes = rating_changes(&state, &id, &players).await;
    let [Some(first), Some(resigner), Some(third)] = changes[..] else {
        panic!("all three are rated against each other: {changes:?}");
    };
    assert!(
        first > 0.0 && third > 0.0,
        "each finisher beat the resigner"
    );
    assert!((first - third).abs() < 1e-9, "the finishers tied on score");
    assert!(resigner < 0.0, "the resigner lost to both");
    assert!(
        (first + resigner + third).abs() < 1e-9,
        "rating moves between them"
    );

    // Four seats: the first seat scores, then resigns first; the second resigns
    // later with nothing; the others play on and finish.
    let (id, players) = started_game_of(&state, &["S1", "S2", "S3", "S4"]).await;
    deal(&state, &id, 0, &['A', 'T'], 20).await;
    let candidate = {
        let game = state.read_game(&id).await.unwrap();
        super::tests_messages::opening_move(&game)
    };
    let app = || build_router(state.clone());
    let token = |seat: usize| players[seat].session_token.as_str();
    accepted(send_place(app(), token(0), &id, 0, candidate).await).await;
    for seat in [1, 2, 3] {
        accepted(send_pass(app(), token(seat), &id, seat as u8).await).await;
    }
    // Seat 0 is on turn again, holding the points: it resigns, then seat 1.
    assert!(state.read_game(&id).await.unwrap().seats()[0].score() > 0);
    accepted(send_resign(app(), token(0), &id, 0).await).await;
    accepted(send_resign(app(), token(1), &id, 1).await).await;
    assert_eq!(
        state.read_game(&id).await.unwrap().status,
        api::GameStatus::Active
    );
    deal(&state, &id, 2, &['A', 'B'], 20).await;
    deal(&state, &id, 3, &['A', 'B'], 20).await;
    pass_until_over(&state, &id, &players).await;
    let changes = rating_changes(&state, &id, &players).await;
    let [Some(earlier), Some(later), Some(third), Some(fourth)] = changes[..] else {
        panic!("all four are rated: {changes:?}");
    };
    assert!((third - fourth).abs() < 1e-9, "the finishers tied on score");
    assert!(third > later, "the finishers rank above the later resigner");
    assert!(
        later > earlier,
        "the later resigner ranks above the earlier, though the earlier scored"
    );
}

/// Box 56, RATE-3: a seat that timed out or was force-resigned has no rating
/// change, is not ranked, and the others' changes equal those of the same game
/// played without it.
#[tokio::test]
async fn a_seat_that_timed_out_or_was_force_resigned_is_not_rated_and_changes_nothing_for_the_rest()
{
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());

    // The game without it: two seats, the second resigns.
    let (id, players) = started_game_of(&state, &["T1", "T2"]).await;
    accepted(send_resign(app(), &players[1].session_token, &id, 1).await).await;
    let without = rating_changes(&state, &id, &players).await;
    assert!(without[0].unwrap() > 0.0 && without[1].unwrap() < 0.0);

    // The same game with a third seat that is force-resigned at once.
    let (id, players) = started_game_of(&state, &["U1", "U2", "U3"]).await;
    accepted(send_force_resign(app(), &players[0].session_token, &id, 2).await).await;
    accepted(send_resign(app(), &players[1].session_token, &id, 1).await).await;
    let with = rating_changes(&state, &id, &players).await;
    assert_eq!(with[2], None, "the force-resigned seat is not rated");
    assert!((with[0].unwrap() - without[0].unwrap()).abs() < 1e-9);
    assert!((with[1].unwrap() - without[1].unwrap()).abs() < 1e-9);

    // And with a third seat that timed out on its turn.
    let (id, players) = started_game_of(&state, &["V1", "V2", "V3"]).await;
    for seat in [0u8, 1] {
        accepted(send_pass(app(), &players[seat as usize].session_token, &id, seat).await).await;
    }
    state
        .lock_game(&id)
        .await
        .expect("the game exists")
        .turn_started_at = now_unix_seconds() - 60 * 60 * 24 * 365;
    expire_overdue_turns(&state).await;
    assert!(state.read_game(&id).await.unwrap().seats()[2].has_left());
    accepted(send_resign(app(), &players[1].session_token, &id, 1).await).await;
    let with = rating_changes(&state, &id, &players).await;
    assert_eq!(with[2], None, "the seat that timed out is not rated");
    assert!((with[0].unwrap() - without[0].unwrap()).abs() < 1e-9);
    assert!((with[1].unwrap() - without[1].unwrap()).abs() < 1e-9);
    let rated: i64 = sqlx::query_scalar("select count(*) from player_ratings where player_id = ?1")
        .bind(&players[2].player_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rated, 0, "and it has no rating row at all");
}

/// Box 60's last clause, GAME-1: an abort of a finished or an aborted game is
/// refused and leaves its ratings as they were.
#[tokio::test]
async fn an_abort_of_a_finished_or_an_aborted_game_is_refused_and_leaves_the_ratings() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let (finished, players) = started_game_of(&state, &["W1", "W2"]).await;
    accepted(send_resign(app(), &players[1].session_token, &finished, 1).await).await;
    let ratings = rating_rows(&state, &finished).await;
    assert_eq!(ratings.len(), 2, "the finished game was rated");
    let (a, token) = (&players[0], &players[0].session_token);
    refused(
        send_abort(app(), token, &finished).await,
        400,
        Reason::GameAlreadyEnded,
    )
    .await;
    assert_eq!(rating_rows(&state, &finished).await, ratings);
    let kept: Vec<(String, f64)> =
        sqlx::query_as("select player_id, rating from player_ratings where player_id = ?1")
            .bind(&a.player_id)
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert_eq!(kept.len(), 1);
    assert!((kept[0].1 - ratings.iter().find(|row| row.0 == a.player_id).unwrap().2).abs() < 1e-9);

    let aborted = alices_open_game(&state, token).await;
    accepted(send_call_off(app(), token, &aborted).await).await;
    refused(
        send_abort(app(), token, &aborted).await,
        400,
        Reason::GameAlreadyEnded,
    )
    .await;
    assert!(rating_rows(&state, &aborted).await.is_empty());
}

// ---- what a client is told, and who did it ------------------------------------------

/// Box 66: no state or event sent to a client names the account that acted,
/// beyond the seat it acted on; the log row's `actor_id` does. (A chat names its
/// author, 71-05b's `ChatPosted { seat, player }`, and a rename its player; both
/// are by design and are left out.) The creator's call-off and an administrator's
/// abort are the same event, told apart in the log.
#[tokio::test]
async fn no_state_or_event_names_the_account_that_acted_but_the_log_row_does() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let alice = register_player(app(), "Alice").await;
    let bob = register_player(app(), "Bob").await;
    let cat = register_player(app(), "Cat").await;
    let accounts = [&alice, &bob, &cat];
    let game_id = create(
        &state,
        &alice.session_token,
        vec![
            human("Alice", SeatClaim::Creator),
            human("Bob", named("Bob")),
            human("Open seat", SeatClaim::Open),
            human("Cat", named("Cat")),
        ],
    )
    .await;
    let mut for_bob = watch(&state, &game_id, &bob).await;
    let mut for_alice = watch(&state, &game_id, &alice).await;

    let mut told: Vec<(String, GameEventDto, String)> = Vec::new();
    let mut step = |what: &str, update: (game_wire::GameView, Option<GameEventDto>)| {
        let (view, because) = update;
        told.push((
            what.to_string(),
            because.expect("a change has its event"),
            json_of(&game_wire::game_to_dto(&view)),
        ));
    };
    let (a, b, c) = (&alice.session_token, &bob.session_token, &cat.session_token);

    macro_rules! change {
        ($what:expr, $token:expr, $message:expr) => {{
            accepted(send(&state, $token, &game_id, $message).await).await;
            let _ = the_one_update(&mut for_alice).await;
            let update = the_one_update(&mut for_bob).await;
            step($what, update);
        }};
    }
    change!("an acceptance", b, M::InvitationAccepted { seat: 1 });
    change!("a seat taken", c, M::InvitationAccepted { seat: 2 });
    change!("a decline", c, M::InvitationDeclined { seat: 3 });
    change!("a keep", a, M::KeepRequested);
    change!("a swap", a, M::SeatsSwapped { a: 0, b: 1 });
    change!("a swap back", a, M::SeatsSwapped { a: 0, b: 1 });
    change!("the start", a, M::Start);
    deal(&state, &game_id, 0, &['A', 'T'], 20).await;
    let candidate = {
        let game = state.read_game(&game_id).await.unwrap();
        super::tests_messages::opening_move(&game)
    };
    change!("a placement", a, M::Place { seat: 0, candidate });
    change!("a pass", b, M::Pass { seat: 1 });
    change!("a force-resign", a, M::ForceResign { seat: 2 });
    change!("a resignation", b, M::Resign { seat: 1 });

    for (what, event, view) in &told {
        let event_json = json_of(event);
        for account in accounts {
            assert!(
                !event_json.contains(&account.player_id),
                "{what}: the event names an account: {event_json}"
            );
        }
        for key in ["actor", "sender", "acted_by", "by_player"] {
            assert!(
                !event_json.contains(&format!("\"{key}")) && !view.contains(&format!("\"{key}")),
                "{what}: a field says who acted ({key})"
            );
        }
    }
    let force = told.iter().find(|row| row.0 == "a force-resign").unwrap();
    assert_eq!(
        json_of(&force.1),
        r#"{"kind":"force_resigned","seat":2}"#,
        "it says whose seat, not whose hand"
    );

    // The log says who did it.
    let log = log_rows(&state, &game_id).await;
    let actor_of = |kind: &str| {
        log.iter()
            .find(|row| row.0 == kind)
            .unwrap_or_else(|| panic!("{kind}"))
            .1
            .clone()
    };
    assert_eq!(
        actor_of("force_resigned").as_deref(),
        Some(alice.player_id.as_str())
    );
    assert_eq!(
        actor_of("resigned").as_deref(),
        Some(bob.player_id.as_str())
    );
    assert_eq!(actor_of("passed").as_deref(), Some(bob.player_id.as_str()));

    // A creator's call-off and an administrator's abort say the same thing.
    let by_creator = alices_open_game(&state, a).await;
    let by_admin = alices_open_game(&state, a).await;
    let mut seen = Vec::new();
    for game in [&by_creator, &by_admin] {
        let mut updates = watch(&state, game, &alice).await;
        if game == &by_creator {
            accepted(send(&state, a, game, M::CallOff).await).await;
        } else {
            let response = send_admin::<()>(
                app(),
                Method::POST,
                &format!("/admin/games/{game}/force-end"),
                loopback_peer(),
                None,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
        }
        let (_, because) = the_one_update(&mut updates).await;
        seen.push(json_of(&because.expect("an event")));
    }
    assert_eq!(seen[0], seen[1], "the same event");
    assert!(!seen[0].contains(&alice.player_id));
    let actor = |game: &String| {
        let game = game.clone();
        let state = state.clone();
        async move {
            log_rows(&state, &game)
                .await
                .into_iter()
                .find(|row| row.0 == "aborted")
                .and_then(|row| row.1)
        }
    };
    assert_eq!(
        actor(&by_creator).await.as_deref(),
        Some(alice.player_id.as_str())
    );
    assert_eq!(actor(&by_admin).await.as_deref(), Some("administrator"));
}

/// Box 66, the rest of its words: across a whole game, a seatless creator's
/// start, force-resign and chat, a rename, and an administrator's abort both
/// before the start and after it, no event names an account but a chat's author
/// (`ChatPosted`) and the renamed player (`UserDetailsUpdated`),
/// `ForceResigned` names no creator, and neither an event nor a state names the
/// administrator; the log's `actor_id` says who acted. (A state names the
/// creator, the seats' players, the invitations' addressees and the chat's
/// authors as facts about the game, not as the actor.)
#[tokio::test]
async fn only_a_chats_author_and_a_renamed_player_are_named_by_an_event_and_nobody_names_the_administrator()
 {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let cat = register_player(app(), "Cat").await;
    let alice = register_player(app(), "Alice").await;
    let bob = register_player(app(), "Bob").await;
    let dan = register_player(app(), "Dan").await;
    let (c, a, b) = (&cat.session_token, &alice.session_token, &bob.session_token);

    // A game its creator holds no seat in, played to its end by a resignation.
    let played = create(
        &state,
        c,
        vec![
            human("Alice", named("Alice")),
            human("Bob", named("Bob")),
            human("Dan", named("Dan")),
        ],
    )
    .await;
    accepted(send_accept(app(), a, &played, 0).await).await;
    accepted(send_accept(app(), b, &played, 1).await).await;
    accepted(send_accept(app(), &dan.session_token, &played, 2).await).await;
    accepted(send_start(app(), c, &played).await).await;
    accepted(send_force_resign(app(), c, &played, 2).await).await;
    accepted(send_chat(app(), c, &played, "carry on").await).await;
    let renamed = send_json_auth(
        app(),
        Method::POST,
        "/auth/update-details",
        Some(a),
        &api::UpdatePlayerDetailsRequest {
            display_name: Some("Alice Two".to_string()),
            email: None,
        },
    )
    .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    accepted(send_pass(app(), a, &played, 0).await).await;
    accepted(send_resign(app(), b, &played, 1).await).await;
    assert_eq!(
        state.read_game(&played).await.unwrap().status,
        api::GameStatus::Finished
    );

    // A call-off by the creator, an abort by the administrator, and one by the
    // administrator of a game in play.
    let by_creator = alices_open_game(&state, a).await;
    accepted(send_call_off(app(), a, &by_creator).await).await;
    let admin_end = |game: String| {
        let router = app();
        async move {
            let response = send_admin::<()>(
                router,
                Method::POST,
                &format!("/admin/games/{game}/force-end"),
                loopback_peer(),
                None,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
        }
    };
    let by_admin_before_the_start = alices_open_game(&state, a).await;
    admin_end(by_admin_before_the_start.clone()).await;
    let (by_admin_in_play, players) = started_game_of(&state, &["P1", "P2"]).await;
    admin_end(by_admin_in_play.clone()).await;

    let mut accounts: Vec<&str> = [&cat, &alice, &bob, &dan]
        .iter()
        .map(|account| account.player_id.as_str())
        .collect();
    accounts.extend(players.iter().map(|player| player.player_id.as_str()));

    let mut states = Vec::new();
    for (game, token) in [
        (&played, c),
        (&by_creator, a),
        (&by_admin_before_the_start, a),
        (&by_admin_in_play, &players[0].session_token),
    ] {
        let rows = log_rows(&state, game).await;
        for (kind, _, payload) in &rows {
            assert!(
                !payload.contains("administrator"),
                "{kind}: an event names the administrator: {payload}"
            );
            if kind == "chat_posted" || kind == "user_details_updated" {
                continue;
            }
            for account in &accounts {
                assert!(
                    !payload.contains(account),
                    "{kind}: an event names an account: {payload}"
                );
            }
        }
        let shown = json_of(&read_game_old(app(), token, game).await);
        assert!(
            !shown.contains("administrator"),
            "a state names the administrator"
        );
        states.push((game, rows));
    }

    let rows = &states[0].1;
    let one = |kind: &str| rows.iter().find(|row| row.0 == kind).expect(kind);
    assert_eq!(one("started").2, r#"{"kind":"started"}"#);
    assert_eq!(
        one("force_resigned").2,
        r#"{"kind":"force_resigned","seat":2}"#,
        "it names the seat, and not the creator whose hand it was"
    );
    assert!(
        one("chat_posted").2.contains(&cat.player_id),
        "a chat names its author"
    );
    assert_eq!(
        one("user_details_updated").2,
        format!(
            r#"{{"kind":"user_details_updated","player":"{}"}}"#,
            alice.player_id
        ),
        "a rename names its player"
    );

    // The log says who acted.
    let actor = |rows: &Vec<(String, Option<String>, String)>, kind: &str| {
        rows.iter()
            .find(|row| row.0 == kind)
            .unwrap_or_else(|| panic!("{kind}"))
            .1
            .clone()
    };
    for (kind, who) in [
        ("started", &cat),
        ("force_resigned", &cat),
        ("chat_posted", &cat),
        ("user_details_updated", &alice),
        ("passed", &alice),
        ("resigned", &bob),
    ] {
        assert_eq!(
            actor(rows, kind).as_deref(),
            Some(who.player_id.as_str()),
            "{kind}"
        );
    }
    assert_eq!(
        actor(&states[1].1, "aborted").as_deref(),
        Some(alice.player_id.as_str())
    );
    assert_eq!(
        actor(&states[2].1, "aborted").as_deref(),
        Some("administrator")
    );
    assert_eq!(
        actor(&states[3].1, "aborted").as_deref(),
        Some("administrator")
    );
    assert!(
        states[3]
            .1
            .iter()
            .any(|row| row.0 == "aborted" && row.2 == r#"{"kind":"aborted"}"#),
        "the administrator's abort in play is an event that names no one"
    );
}

/// Box 65, ADM-2: `admin_delete_game` deletes a game not started and a game
/// over, and refuses a game in play with `GAME_IN_PLAY` (400), leaving the game
/// and every row of it as they were; once the administrator ends it, it deletes.
#[tokio::test]
async fn the_admin_deletes_a_game_not_started_and_a_game_over_and_refuses_one_in_play() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let alice = register_player(app(), "Alice").await;
    let a = &alice.session_token;
    let waiting = alices_open_game(&state, a).await;
    let aborted = alices_open_game(&state, a).await;
    accepted(send_call_off(app(), a, &aborted).await).await;
    let (finished, players) = started_game_of(&state, &["X1", "X2"]).await;
    accepted(send_resign(app(), &players[1].session_token, &finished, 1).await).await;
    let (in_play, players) = started_game_of(&state, &["Y1", "Y2"]).await;
    accepted(send_chat(app(), &players[1].session_token, &in_play, "hello").await).await;
    accepted(send_pass(app(), &players[0].session_token, &in_play, 0).await).await;

    let delete = |game: String| {
        let router = app();
        async move {
            send_admin::<()>(
                router,
                Method::DELETE,
                &format!("/admin/games/{game}"),
                loopback_peer(),
                None,
            )
            .await
        }
    };
    // Every row the game has, and what memory holds of it.
    let picture = |game: String| {
        let state = state.clone();
        async move {
            let mut rows = Vec::new();
            for table in [
                "games",
                "game_participants",
                "game_moves",
                "game_messages",
                "game_invitations",
                "game_events",
            ] {
                let key = if table == "games" { "id" } else { "game_id" };
                let rows_of = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "select * from {table} where {key} = ?1"
                )))
                .bind(&game)
                .fetch_all(&state.db)
                .await
                .unwrap();
                rows.push((table, rows_of.len()));
            }
            let stored: String =
                sqlx::query_scalar("select snapshot_json from games where id = ?1")
                    .bind(&game)
                    .fetch_one(&state.db)
                    .await
                    .unwrap();
            let held = state
                .read_game(&game)
                .await
                .map(|g| (g.version(), g.status));
            (rows, stored, held)
        }
    };

    let before = picture(in_play.clone()).await;
    assert!(
        before.0.iter().all(|(_, count)| *count > 0),
        "the game has rows in every table: {:?}",
        before.0
    );
    let refusal = delete(in_play.clone()).await;
    refused(refusal, 400, Reason::GameInPlay).await;
    assert_eq!(
        picture(in_play.clone()).await,
        before,
        "a refused deletion changes nothing"
    );
    assert!(state.read_game(&in_play).await.is_some());

    for game in [&waiting, &aborted, &finished] {
        let response = delete(game.clone()).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT, "{game}");
        assert!(state.read_game(game).await.is_none());
    }
    assert_eq!(games_in_the_database(&state).await, vec![in_play.clone()]);

    // The administrator aborts it, and then it is not in play.
    let ended = send_admin::<()>(
        app(),
        Method::POST,
        &format!("/admin/games/{in_play}/force-end"),
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(ended.status(), StatusCode::OK);
    assert_eq!(
        delete(in_play.clone()).await.status(),
        StatusCode::NO_CONTENT
    );
    assert!(games_in_the_database(&state).await.is_empty());
}

// ---- a bot comes on turn ---------------------------------------------------------------

/// Box 57: a bot comes on turn and plays after a timeout and after a
/// force-resign hands it the turn, not only after a move.
#[tokio::test]
async fn a_bot_plays_when_a_timeout_or_a_force_resign_hands_it_the_turn() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let engine = CreateSeatRequest {
        kind: api::SeatKind::Engine,
        display_name: "Greedy".to_string(),
        engine_id: Some("greedy-v1".to_string()),
        claim: None,
    };

    for how in ["a force-resign", "a timeout"] {
        let alice = register_player(app(), &format!("Alice {how}")).await;
        let bob = register_player(app(), &format!("Bob {how}")).await;
        let (a, b) = (&alice.session_token, &bob.session_token);
        let id = create(
            &state,
            a,
            vec![
                human("Alice", SeatClaim::Creator),
                human("Bob", named(&bob.display_name)),
                engine.clone(),
            ],
        )
        .await;
        accepted(send_accept(app(), b, &id, 1).await).await;
        accepted(send_start(app(), a, &id).await).await;
        // Alice passes, so Bob is on turn: the engine is two seats away.
        accepted(send_pass(app(), a, &id, 0).await).await;
        assert_eq!(state.read_game(&id).await.unwrap().current_seat, 1);

        if how == "a force-resign" {
            accepted(send_force_resign(app(), a, &id, 1).await).await;
        } else {
            state.lock_game(&id).await.unwrap().turn_started_at =
                now_unix_seconds() - 60 * 60 * 24 * 365;
            expire_overdue_turns(&state).await;
        }
        assert!(
            state.read_game(&id).await.unwrap().seats()[1].has_left(),
            "{how}"
        );
        super::tests::wait_for_game(&state, &id, "the engine has played", |game| {
            game.moves.iter().any(|record| record.seat_number == 2)
        })
        .await;
    }
}

/// Box 69, the mixed roster: one game with an own seat, a bot, a named, an
/// emailed and an open seat goes through creation, a resignation, a timeout, an
/// abort and deletion (here, over the routes, since a timeout needs the clock).
#[tokio::test]
async fn one_game_of_every_kind_of_seat_goes_through_resignation_timeout_abort_and_deletion() {
    let state = create_test_state(&test_database_url()).await;
    let app = || build_router(state.clone());
    let [alice, bob, dave, cat] = [
        register_player(app(), "Alice").await,
        register_player(app(), "Bob").await,
        register_player(app(), "Dave").await,
        register_player(app(), "Cat").await,
    ];
    let a = &alice.session_token;

    // Creation: five seats of five kinds.
    let id = create(
        &state,
        a,
        vec![
            human("Alice", SeatClaim::Creator),
            CreateSeatRequest {
                kind: api::SeatKind::Engine,
                display_name: "Greedy".to_string(),
                engine_id: Some("greedy-v1".to_string()),
                claim: None,
            },
            human("Bob", named("Bob")),
            human(
                "dave@example.com",
                SeatClaim::Email {
                    email: "dave@example.com".to_string(),
                },
            ),
            human("Open seat", SeatClaim::Open),
        ],
    )
    .await;
    let created: api::game::GameStateDto =
        read_json(send_empty_auth(app(), Method::GET, &format!("/games/{id}"), Some(a)).await)
            .await;
    let states: Vec<_> = created.seats.iter().map(|held| &held.state).collect();
    assert!(matches!(states[0], SeatStateDto::Claimed), "the own seat");
    assert!(matches!(states[1], SeatStateDto::Claimed), "the bot's");
    assert!(
        matches!(
            states[2],
            SeatStateDto::Invited {
                invitation: api::game::InvitationDto::ByName { .. }
            }
        ),
        "the named"
    );
    assert!(
        matches!(
            states[3],
            SeatStateDto::Invited {
                invitation: api::game::InvitationDto::Email { .. }
            }
        ),
        "the emailed"
    );
    assert!(
        matches!(
            states[4],
            SeatStateDto::Invited {
                invitation: api::game::InvitationDto::Open
            }
        ),
        "the open"
    );

    // Everyone answers, and the game starts with five seats.
    accepted(send_accept(app(), &bob.session_token, &id, 2).await).await;
    let link = invitation_of(&state, &id, 3).await;
    let by_link = accept_link(&state, Some(&dave.session_token), &link).await;
    assert_eq!(by_link.status(), StatusCode::OK);
    accepted(send_accept(app(), &cat.session_token, &id, 4).await).await;
    accepted(send_start(app(), a, &id).await).await;
    assert_eq!(state.read_game(&id).await.unwrap().seats().len(), 5);

    // Alice passes; the bot plays; Bob is on turn and resigns.
    accepted(send_pass(app(), a, &id, 0).await).await;
    super::tests::wait_for_game(&state, &id, "the bot has played", |game| {
        game.moves.iter().any(|record| record.seat_number == 1)
    })
    .await;
    accepted(send_resign(app(), &bob.session_token, &id, 2).await).await;
    {
        let game = state.read_game(&id).await.unwrap();
        assert_eq!(
            game.status,
            api::GameStatus::Active,
            "four are still playing"
        );
        assert_eq!(game.current_seat, 3, "Dave is on turn");
    }

    // Dave's time runs out.
    state.lock_game(&id).await.unwrap().turn_started_at = now_unix_seconds() - 60 * 60 * 24 * 365;
    expire_overdue_turns(&state).await;
    {
        let game = state.read_game(&id).await.unwrap();
        assert!(game.seats()[3].has_left(), "Dave timed out");
        assert_eq!(
            game.status,
            api::GameStatus::Active,
            "three are still playing"
        );
    }

    // Alice aborts, and the administrator deletes the game.
    let aborted = accepted(send_abort(app(), a, &id).await).await;
    assert_eq!(aborted.game.status, api::GameStatus::Aborted);
    let response = send_admin::<()>(
        app(),
        Method::DELETE,
        &format!("/admin/games/{id}"),
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let gone = send_empty_auth(app(), Method::GET, &format!("/games/{id}"), Some(a)).await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
}

/// DEL-5 and 71-04: before the start a game is listed to its creator, its
/// participants and its unanswered invitees. A creator's withdrawal of
/// another player's seat, and a decline, take the game off that player's list
/// at once; the creator's withdrawal of their own seat keeps it on theirs.
#[tokio::test]
async fn a_spent_seat_takes_the_game_off_its_players_list_and_the_creators_own_does_not() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let waiting = super::tests::create_two_human_game_waiting(app.clone()).await;
    let alice = &waiting.alice.session_token;
    let carol = &super::tests::register_player(app.clone(), "Carol")
        .await
        .session_token;
    let id = &waiting.game.id;
    let listed = |token: String| {
        let app = app.clone();
        let id = id.clone();
        async move {
            let games: Vec<api::game::GameSummaryDto> = super::tests::read_json(
                super::tests::send_empty_auth(app, Method::GET, "/games", Some(&token)).await,
            )
            .await;
            games.iter().any(|game| game.id == id)
        }
    };
    accepted(
        send_add_seat(
            app.clone(),
            alice,
            id,
            api::game::NewSeatDto::ByName {
                display_name: "Carol".to_string(),
            },
        )
        .await,
    )
    .await;
    assert!(listed(carol.clone()).await, "an unanswered invitee has it");

    accepted(send_withdraw(app.clone(), alice, id, 2).await).await;
    assert!(!listed(carol.clone()).await, "the creator spent his seat");
    assert_eq!(
        super::tests::send_empty_auth(
            app.clone(),
            Method::GET,
            &format!("/games/{id}"),
            Some(carol)
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    accepted(send_withdraw(app.clone(), alice, id, 0).await).await;
    assert!(listed(alice.clone()).await, "the creator keeps the game");
}

/// After a decline, or a withdrawal by the player or the creator, opening the
/// game answers 403, unless the caller is the creator or holds another seat.
#[tokio::test]
async fn a_spent_seat_shuts_its_player_out_of_the_game_unless_creator_or_seated_again() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let waiting = super::tests::create_two_human_game_waiting(app.clone()).await;
    let alice = &waiting.alice.session_token;
    let held = &waiting.bob.session_token;
    let carol = &super::tests::register_player(app.clone(), "Carol")
        .await
        .session_token;
    let id = &waiting.game.id;
    let open = |token: String| {
        let app = app.clone();
        let id = id.clone();
        async move {
            super::tests::send_empty_auth(app, Method::GET, &format!("/games/{id}"), Some(&token))
                .await
                .status()
        }
    };
    let by_name = |app: Router, token: String, id: String| async move {
        accepted(
            send_add_seat(
                app,
                &token,
                &id,
                api::game::NewSeatDto::ByName {
                    display_name: "Carol".to_string(),
                },
            )
            .await,
        )
        .await;
    };

    // Declined.
    by_name(app.clone(), alice.clone(), id.clone()).await;
    assert_eq!(open(carol.clone()).await, StatusCode::OK, "invited");
    accepted(send_decline(app.clone(), carol, id, 2).await).await;
    assert_eq!(open(carol.clone()).await, StatusCode::FORBIDDEN, "declined");

    // Withdrawn by the player, and by the creator.
    by_name(app.clone(), alice.clone(), id.clone()).await;
    accepted(send_accept(app.clone(), carol, id, 3).await).await;
    accepted(send_withdraw(app.clone(), carol, id, 3).await).await;
    assert_eq!(open(carol.clone()).await, StatusCode::FORBIDDEN, "withdrew");
    by_name(app.clone(), alice.clone(), id.clone()).await;
    accepted(send_withdraw(app.clone(), alice, id, 4).await).await;
    assert_eq!(
        open(carol.clone()).await,
        StatusCode::FORBIDDEN,
        "withdrawn"
    );

    // Another seat held: Bob holds one and declines a second.
    accepted(
        send_add_seat(
            app.clone(),
            alice,
            id,
            api::game::NewSeatDto::ByName {
                display_name: "Bob".to_string(),
            },
        )
        .await,
    )
    .await;
    accepted(send_decline(app.clone(), held, id, 5).await).await;
    assert_eq!(open(held.clone()).await, StatusCode::OK, "still seated");

    // The creator, with their own seat withdrawn.
    accepted(send_withdraw(app.clone(), alice, id, 0).await).await;
    assert_eq!(open(alice.clone()).await, StatusCode::OK, "the creator");
}
