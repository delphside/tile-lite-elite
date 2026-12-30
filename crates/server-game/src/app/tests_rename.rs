//! A rename reaches every game that names the player (#268 *#71 WP A: Core Game
//! Lifecycle*, 71-test-wp-a, box 33; 71-03's counter table, 71-05b's
//! `UserDetailsUpdated`, 71-09's rename argument).
//!
//! Written from the box's words: a rename moves the version of each game the
//! player is named in by one, logs one `user_details_updated` row whose actor is
//! the renamed player, and tells every client watching the game. The set is
//! what `GameSession::mentioned_players` names (a seat's player, a declined or
//! withdrawn seat's included, an invited seat's addressee, the creator, a chat
//! entry's author) in every state; a game that no longer names the account is
//! sent nothing.

use super::tests::{
    create_test_state, read_json, register_player, send_json_auth, test_database_url,
};
use super::tests_game_service::{kinds, log, version_of};
use super::tests_send::*;
use super::*;
use api::game::GameEventDto;
use api::{CreateGameRequest, CreateSeatRequest, PlayerSessionDto, SeatClaim, SeatKind};
use axum::http::Method;

/// How the renamed player is named in a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Holds a seat in it.
    Seat,
    /// Its creator, holding no seat.
    Creator,
    /// A seat is invited by name to them, and they have not answered.
    Addressee,
    /// A seat of theirs they declined.
    Declined,
    /// A seat of theirs the creator withdrew.
    Withdrawn,
    /// Named only by a chat entry: their seat was withdrawn before the start,
    /// which dropped it.
    ChatAuthor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    Active,
    Finished,
    Aborted,
}

struct Cast {
    alice: PlayerSessionDto,
    bob: PlayerSessionDto,
    zed: PlayerSessionDto,
}

async fn cast(app: &Router) -> Cast {
    Cast {
        alice: register_player(app.clone(), "Alice").await,
        bob: register_player(app.clone(), "Bob").await,
        zed: register_player(app.clone(), "Zed").await,
    }
}

fn seat(name: &str, claim: SeatClaim) -> CreateSeatRequest {
    CreateSeatRequest {
        kind: SeatKind::Human,
        display_name: name.to_string(),
        engine_id: None,
        claim: Some(claim),
    }
}

fn named(name: &str) -> SeatClaim {
    SeatClaim::Named {
        display_name: name.to_string(),
    }
}

async fn create(app: &Router, creator: &PlayerSessionDto, seats: Vec<CreateSeatRequest>) -> String {
    let created: api::game::GameStateDto = read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&creator.session_token),
            &CreateGameRequest {
                seats,
                seed: Some(1),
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
    created.id
}

async fn ok(answer: Answer) {
    accepted(answer).await;
}

/// A game in which `zed` is named as `role` says, taken to `state`; `None`
/// where a game cannot be in that state with that role (the start drops a
/// declined or withdrawn seat and refuses while a seat is still invited).
async fn game_with(
    app: &Router,
    app_state: &AppState,
    cast: &Cast,
    role: Role,
    state: State,
) -> Option<String> {
    let Cast { alice, bob, zed } = cast;
    let (a, b, z) = (&alice.session_token, &bob.session_token, &zed.session_token);
    let (id, creator, bobs_seat) = match role {
        Role::Creator => {
            let id = create(
                app,
                zed,
                vec![seat("Alice", named("Alice")), seat("Bob", named("Bob"))],
            )
            .await;
            ok(send_accept(app.clone(), a, &id, 0).await).await;
            ok(send_accept(app.clone(), b, &id, 1).await).await;
            (id, z, 1u8)
        }
        _ => {
            let id = create(
                app,
                alice,
                vec![
                    seat("Alice", SeatClaim::Creator),
                    seat("Bob", named("Bob")),
                    seat("Zed", named("Zed")),
                ],
            )
            .await;
            ok(send_accept(app.clone(), b, &id, 1).await).await;
            match role {
                Role::Seat => ok(send_accept(app.clone(), z, &id, 2).await).await,
                Role::Addressee => {}
                Role::Declined => ok(send_decline(app.clone(), z, &id, 2).await).await,
                Role::Withdrawn => {
                    ok(send_accept(app.clone(), z, &id, 2).await).await;
                    ok(send_withdraw(app.clone(), a, &id, 2).await).await;
                }
                Role::ChatAuthor => {
                    ok(send_accept(app.clone(), z, &id, 2).await).await;
                    ok(send_chat(app.clone(), z, &id, "hello").await).await;
                    ok(send_withdraw(app.clone(), z, &id, 2).await).await;
                }
                Role::Creator => unreachable!(),
            }
            (id, a, 1u8)
        }
    };
    let starts = matches!(state, State::Active | State::Finished);
    // The start drops a spent seat, so the role is only there before it, and an
    // invitation still pending stops the start.
    if starts && matches!(role, Role::Addressee | Role::Declined | Role::Withdrawn) {
        return None;
    }
    // A chat-only name needs the start to have dropped the seat.
    if role == Role::ChatAuthor && state == State::Waiting {
        return None;
    }
    match state {
        State::Waiting => {}
        State::Active | State::Finished => {
            ok(send_start(app.clone(), creator, &id).await).await;
            if state == State::Finished {
                // Bob's seat (number 1) resigns, and Zed's where Zed holds one:
                // one seat is left playing.
                ok(send_resign(app.clone(), b, &id, bobs_seat).await).await;
                if role == Role::Seat {
                    ok(send_resign(app.clone(), z, &id, 2).await).await;
                }
            }
        }
        State::Aborted => {
            // A chat author's withdrawn seat stays in a game aborted while it
            // waits, which would name Zed as a seat as well as in the chat: the
            // game is started first, which drops the seat, so only the chat
            // entry names him.
            if role == Role::ChatAuthor {
                ok(send_start(app.clone(), creator, &id).await).await;
                ok(send_abort(app.clone(), creator, &id).await).await;
            } else {
                ok(send_call_off(app.clone(), creator, &id).await).await;
            }
            if role == Role::ChatAuthor {
                // What the comment above says, held: the game names Zed in the
                // chat and in no seat, so a fan-out that finds it is finding
                // the chat entry.
                let game = app_state.read_game(&id).await.expect("the game is held");
                let zed = Some(zed.player_id.clone());
                assert!(
                    game.seats()
                        .iter()
                        .all(|seat| seat.player.as_ref().map(|p| &p.0) != zed.as_ref()),
                    "the aborted chat-author game names no seat for Zed"
                );
                assert!(
                    !game.seats().iter().any(|seat| matches!(
                        &seat.state,
                        crate::game_state::SeatState::Invited { addressee: Some(a), .. }
                            if Some(&a.0) == zed.as_ref()
                    )),
                    "no seat is invited by name to Zed"
                );
                assert!(
                    game.messages
                        .iter()
                        .any(|m| m.posted().map(|(player, ..)| player) == zed.as_deref()),
                    "the chat names Zed"
                );
            }
        }
    }
    Some(id)
}

async fn last_activity(state: &AppState, game_id: &str) -> i64 {
    sqlx::query_scalar("select last_activity_at from games where id = ?1")
        .bind(game_id)
        .fetch_one(&state.db)
        .await
        .expect("the game has its activity")
}

async fn rename(app: &Router, who: &PlayerSessionDto, display_name: &str) -> StatusCode {
    send_json_auth(
        app.clone(),
        Method::POST,
        "/auth/update-details",
        Some(&who.session_token),
        &api::UpdatePlayerDetailsRequest {
            display_name: Some(display_name.to_string()),
            email: None,
        },
    )
    .await
    .status()
}

fn updates(log: &[crate::persistence::LoggedEvent]) -> Vec<&crate::persistence::LoggedEvent> {
    log.iter()
        .filter(|row| row.kind == "user_details_updated")
        .collect()
}

/// Box 33: for each way a game names the player and each state it can be in,
/// one rename moves the version by one and logs one `user_details_updated` row
/// whose actor is the player; a game that does not name them, and a game the
/// start has made stop naming them, are left as they were.
#[tokio::test]
async fn a_rename_reaches_every_game_that_names_the_player_in_every_state() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let cast = cast(&app).await;

    let mut reached = Vec::new();
    for role in [
        Role::Seat,
        Role::Creator,
        Role::Addressee,
        Role::Declined,
        Role::Withdrawn,
        Role::ChatAuthor,
    ] {
        for game_state in [
            State::Waiting,
            State::Active,
            State::Finished,
            State::Aborted,
        ] {
            if let Some(id) = game_with(&app, &state, &cast, role, game_state).await {
                reached.push((role, game_state, id));
            }
        }
    }
    // Every role in every state it can be in: a seat or the creator in all
    // four; a pending, declined or withdrawn seat before the start and in an
    // aborted game, which freezes its seats; a chat alone once the start has
    // dropped the seat, in an aborted game too (see `game_with`).
    assert_eq!(reached.len(), 4 + 4 + 2 + 2 + 2 + 3);

    // Games that must not be touched: Alice and Bob alone, and the one in which
    // the start has dropped Zed's declined seat and the chat names no one.
    let strangers = {
        let id = create(
            &app,
            &cast.alice,
            vec![seat("Alice", SeatClaim::Creator), seat("Bob", named("Bob"))],
        )
        .await;
        ok(send_accept(app.clone(), &cast.bob.session_token, &id, 1).await).await;
        let dropped = {
            let id = create(
                &app,
                &cast.alice,
                vec![
                    seat("Alice", SeatClaim::Creator),
                    seat("Bob", named("Bob")),
                    seat("Zed", named("Zed")),
                ],
            )
            .await;
            ok(send_accept(app.clone(), &cast.bob.session_token, &id, 1).await).await;
            ok(send_decline(app.clone(), &cast.zed.session_token, &id, 2).await).await;
            ok(send_start(app.clone(), &cast.alice.session_token, &id).await).await;
            id
        };
        [id, dropped]
    };

    let mut before = Vec::new();
    let mut activity = Vec::new();
    for (_, _, id) in &reached {
        before.push((version_of(&state, id).await, log(&state, id).await.len()));
        // Backdated, so a rename that did set it would show within a second.
        sqlx::query("update games set last_activity_at = 1 where id = ?1")
            .bind(id)
            .execute(&state.db)
            .await
            .unwrap();
        activity.push(last_activity(&state, id).await);
    }
    let mut stranger_before = Vec::new();
    for id in &strangers {
        stranger_before.push((version_of(&state, id).await, log(&state, id).await.len()));
    }

    assert_eq!(rename(&app, &cast.zed, "Zed Renamed").await, StatusCode::OK);

    for ((role, game_state, id), (version, rows)) in reached.iter().zip(before) {
        let name = format!("{role:?} in a {game_state:?} game");
        assert_eq!(version_of(&state, id).await, version + 1, "{name}");
        let after = log(&state, id).await;
        assert_eq!(after.len(), rows + 1, "{name}: one row");
        let renamed = updates(&after);
        assert_eq!(renamed.len(), 1, "{name}: one user_details_updated row");
        assert_eq!(
            renamed[0].actor_id.as_deref(),
            Some(cast.zed.player_id.as_str()),
            "{name}: the actor is the renamed player"
        );
        assert_eq!(renamed[0].version, version + 1, "{name}");
        assert_eq!(
            kinds(&after).last().copied(),
            Some("user_details_updated"),
            "{name}: it is the latest change"
        );
    }
    // A rename is not RET-3's activity (box 34): no game's `last_activity_at`
    // moved.
    for ((_, _, id), was) in reached.iter().zip(activity) {
        assert_eq!(last_activity(&state, id).await, was, "{id}");
    }
    for (id, (version, rows)) in strangers.iter().zip(stranger_before) {
        assert_eq!(
            version_of(&state, id).await,
            version,
            "a game not naming Zed"
        );
        assert_eq!(log(&state, id).await.len(), rows);
        assert!(updates(&log(&state, id).await).is_empty());
    }
}

/// A rename to the name the player already has, and a change of email alone,
/// send nothing to any game.
#[tokio::test]
async fn a_rename_to_the_same_name_sends_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let cast = cast(&app).await;
    let id = game_with(&app, &state, &cast, Role::Seat, State::Active)
        .await
        .expect("a game");
    let (version, rows) = (version_of(&state, &id).await, log(&state, &id).await.len());

    assert_eq!(rename(&app, &cast.zed, "Zed").await, StatusCode::OK);
    let email_only = send_json_auth(
        app.clone(),
        Method::POST,
        "/auth/update-details",
        Some(&cast.zed.session_token),
        &api::UpdatePlayerDetailsRequest {
            display_name: None,
            email: Some("zed2@example.com".to_string()),
        },
    )
    .await;
    assert_eq!(email_only.status(), StatusCode::OK);

    assert_eq!(version_of(&state, &id).await, version);
    assert_eq!(log(&state, &id).await.len(), rows);

    // The control: a different name does reach it.
    assert_eq!(rename(&app, &cast.zed, "Zedd").await, StatusCode::OK);
    assert_eq!(version_of(&state, &id).await, version + 1);
}

/// A name that only adds invisible characters to the stored one maps back to the
/// stored name: the rename succeeds, changes nothing and tells no game.
#[tokio::test]
async fn a_rename_that_only_adds_invisible_characters_changes_nothing_and_tells_no_game() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let cast = cast(&app).await;
    let id = game_with(&app, &state, &cast, Role::Seat, State::Active)
        .await
        .expect("a game");
    let (version, rows) = (version_of(&state, &id).await, log(&state, &id).await.len());

    assert_eq!(rename(&app, &cast.zed, "Zed\u{200B}").await, StatusCode::OK);

    let stored: String = sqlx::query_scalar("select display_name from players where id = ?1")
        .bind(&cast.zed.player_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(stored, "Zed");
    assert_eq!(version_of(&state, &id).await, version);
    assert_eq!(log(&state, &id).await.len(), rows);
}

/// A game that no longer names the player, which `prepare` finds under the
/// game's lock, applies nothing and moves no version, though it is sent the
/// rename.
#[tokio::test]
async fn a_game_that_no_longer_names_the_player_applies_nothing() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let cast = cast(&app).await;
    // Zed declined, and the start dropped the seat: nothing names Zed.
    let id = {
        let id = create(
            &app,
            &cast.alice,
            vec![
                seat("Alice", SeatClaim::Creator),
                seat("Bob", named("Bob")),
                seat("Zed", named("Zed")),
            ],
        )
        .await;
        ok(send_accept(app.clone(), &cast.bob.session_token, &id, 1).await).await;
        ok(send_decline(app.clone(), &cast.zed.session_token, &id, 2).await).await;
        ok(send_start(app.clone(), &cast.alice.session_token, &id).await).await;
        id
    };
    let (version, rows) = (version_of(&state, &id).await, log(&state, &id).await.len());
    let mut watcher = watch(&state, &id, &cast.alice).await;

    game_service::tell_games_of_rename(&state, &cast.zed.player_id).await;

    assert_eq!(version_of(&state, &id).await, version);
    assert_eq!(log(&state, &id).await.len(), rows);
    assert!(published(&mut watcher).await.is_empty(), "nothing was told");

    // The same message to a game that does name the account is applied, which
    // is why the check is made before it: `apply` has nothing to check.
    game_service::tell_games_of_rename(&state, &cast.alice.player_id).await;
    assert_eq!(version_of(&state, &id).await, version + 1);
}

/// A second client watching the game is told, within one update, of the
/// player's new name, and of nothing else.
#[tokio::test]
async fn a_client_watching_the_game_is_told_the_new_name() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let cast = cast(&app).await;
    let id = game_with(&app, &state, &cast, Role::Seat, State::Waiting)
        .await
        .expect("a game");
    let mut watcher = watch(&state, &id, &cast.alice).await;

    assert_eq!(rename(&app, &cast.zed, "Zed Renamed").await, StatusCode::OK);

    let told = published(&mut watcher).await;
    assert_eq!(told.len(), 1, "one update: {told:?}");
    let game_wire::GameUpdate::Game { view, because } = &told[0] else {
        panic!("a game's state, got {:?}", told[0]);
    };
    assert_eq!(
        because,
        &Some(GameEventDto::UserDetailsUpdated {
            player: cast.zed.player_id.clone()
        })
    );
    assert_eq!(
        view.players
            .iter()
            .find(|player| player.id.0 == cast.zed.player_id)
            .map(|player| player.display_name.as_str()),
        Some("Zed Renamed")
    );
}

/// Every stored game is held: a game is in the server's map from the moment it
/// is saved, before the invitation emails and the creator's view, so a rename
/// sent in that window reaches it. (Were the handle put in after them, the
/// fan-out, which visits the held games, would miss it.)
#[tokio::test]
async fn a_game_is_held_from_the_moment_it_is_saved_so_a_rename_reaches_it() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let cast = cast(&app).await;
    let seats = [&cast.alice, &cast.zed]
        .iter()
        .map(|who| {
            Seat::claimed(
                Some(PlayerId(who.player_id.clone())),
                "Player".to_string(),
                api::SeatKind::Human,
                None,
            )
        })
        .collect();
    let game = GameSession::new(
        Uuid::new_v4().to_string(),
        seats,
        Some(cast.alice.player_id.clone()),
        7,
        rules_shared::VariantRules::official(),
        3600,
    );
    let id = game.id.clone();

    // Nothing else has been awaited: the emails and the view come after this.
    game_service::create(&state, game, &cast.alice.player_id, false)
        .await
        .expect("a new game is saved");
    assert!(state.game_handle(&id).await.is_some(), "the game is held");

    game_service::tell_games_of_rename(&state, &cast.zed.player_id).await;

    assert_eq!(version_of(&state, &id).await, 2);
    assert_eq!(
        kinds(&log(&state, &id).await),
        ["created", "user_details_updated"]
    );
}
