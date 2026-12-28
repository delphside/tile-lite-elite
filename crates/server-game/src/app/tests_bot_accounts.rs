//! The bots' accounts (71-09, 71-06b; #66): an account with no address and no
//! password that is read as a bot's and nobody else's, a name no person can
//! take, the list of bots the server runs and what it refuses at start-up, a
//! bot's rating held on its account, and a listed bot's account that cannot be
//! deleted. Written from the rules those documents state.

use super::tests::{
    create_test_state, loopback_peer, read_json, register_player, send_admin, send_json,
    send_json_auth, test_database_url,
};
use super::tests_send::*;
use super::*;
use crate::persistence::game_log_tests::{TempDatabase, pool_at};
use crate::persistence::{self, Credentials};
use api::game::NewSeatDto;
use axum::http::Method;

fn email() -> crate::email::EmailConfig {
    crate::email::EmailConfig::new(None, "Tile Lite Elite <noreply@example.com>".to_string())
}

async fn start_with(url: &str, bots: Option<&str>) -> Result<AppState, StartError> {
    AppState::new_with_bots(url, "http://127.0.0.1:8080".to_string(), email(), bots).await
}

/// The refusal's text: the server does not start, and the message names the
/// setting (G4).
async fn refused(url: &str, bots: &str) -> String {
    match start_with(url, Some(bots)).await {
        Ok(_) => panic!("{bots:?} should stop the server"),
        Err(error) => error.to_string(),
    }
}

// --- the rule on a row ---------------------------------------------------------

#[tokio::test]
async fn a_bot_row_with_an_address_or_a_password_is_an_error_to_read() {
    let state = create_test_state(&test_database_url()).await;
    persistence::create_bot_player(&state.db, "b1", "Ghost (bot)")
        .await
        .unwrap();
    assert!(
        persistence::get_player_by_id(&state.db, "b1")
            .await
            .unwrap()
            .unwrap()
            .is_bot()
    );

    sqlx::query("update players set email = 'ghost@example.com' where id = 'b1'")
        .execute(&state.db)
        .await
        .unwrap();
    assert!(
        persistence::get_player_by_id(&state.db, "b1")
            .await
            .is_err()
    );
    sqlx::query("update players set email = null, password_hash = 'h' where id = 'b1'")
        .execute(&state.db)
        .await
        .unwrap();
    assert!(
        persistence::get_player_by_id(&state.db, "b1")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_person_row_without_an_address_or_a_password_is_an_error_to_read() {
    let state = create_test_state(&test_database_url()).await;
    let alice = register_player(build_router(state.clone()), "Alice").await;
    assert!(
        persistence::get_player_by_id(&state.db, &alice.player_id)
            .await
            .unwrap()
            .is_some_and(|row| !row.is_bot())
    );

    for column in ["email", "password_hash"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update players set {column} = null where id = ?1"
        )))
        .bind(&alice.player_id)
        .execute(&state.db)
        .await
        .unwrap();
        assert!(
            persistence::get_player_by_id(&state.db, &alice.player_id)
                .await
                .is_err(),
            "a person with no {column}"
        );
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update players set {column} = 'x' where id = ?1"
        )))
        .bind(&alice.player_id)
        .execute(&state.db)
        .await
        .unwrap();
    }
    assert!(matches!(
        persistence::get_player_by_id(&state.db, &alice.player_id)
            .await
            .unwrap()
            .unwrap()
            .credentials,
        Credentials::Human { .. }
    ));
}

/// A row is a bot's or a person's by its credentials, not by its name: a person
/// who registered before the rule was widened keeps signing in, and a rename to
/// another name the rule refuses is still refused.
#[tokio::test]
async fn a_person_whose_name_the_rule_now_refuses_loads_and_signs_in() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let zed = register_player(app.clone(), "Zed").await;
    sqlx::query(
        "update players set display_name = 'Zed(bot)', display_name_folded = 'zed(bot)'
         where id = ?1",
    )
    .bind(&zed.player_id)
    .execute(&state.db)
    .await
    .unwrap();

    let row = persistence::get_player_by_id(&state.db, &zed.player_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!row.is_bot(), "a row with credentials is a person");
    assert_eq!(row.display_name, "Zed(bot)");

    let response = send_json(
        app.clone(),
        Method::POST,
        "/auth/login",
        &api::LoginPlayerRequest {
            display_name: "Zed(bot)".to_string(),
            password: "correct horse battery staple".to_string(),
            stay_logged_in: false,
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let session = read_json::<api::PlayerSessionDto>(response).await;

    // Renaming to another such name is refused; to an ordinary name it succeeds.
    for name in ["Zed (bot)", "Zed(BOT)"] {
        let response = send_json_auth(
            app.clone(),
            Method::POST,
            "/auth/update-details",
            Some(&session.session_token),
            &api::UpdatePlayerDetailsRequest {
                display_name: Some(name.to_string()),
                email: None,
            },
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name:?}");
    }
}

#[tokio::test]
async fn a_password_sign_in_to_a_bot_always_fails() {
    let state = create_test_state(&test_database_url()).await;
    let bot = state
        .bot_list
        .named("greedy-v1")
        .unwrap()
        .display_name
        .clone();
    let app = build_router(state);
    for password in [
        "",
        "correct horse battery staple",
        "$argon2id$v=19$m=1,t=1,p=1$x$y",
        // The passphrase the decoy hash was made from: where a bot has no hash
        // of its own the login verifies against the decoy, so only the refusal
        // of a bot's account stops this one.
        "decoy — nobody holds this passphrase",
    ] {
        let response = send_json(
            app.clone(),
            Method::POST,
            "/auth/login",
            &api::LoginPlayerRequest {
                display_name: bot.clone(),
                password: password.to_string(),
                stay_logged_in: false,
            },
        )
        .await;
        assert!(
            response.status().is_client_error(),
            "signing in to {bot} with {password:?} gave {}",
            response.status()
        );
    }
}

async fn register(app: &Router, name: &str) -> axum::http::Response<axum::body::Body> {
    send_json(
        app.clone(),
        Method::POST,
        "/auth/register",
        &api::RegisterPlayerRequest {
            display_name: name.to_string(),
            email: format!("{}@example.com", name.len()),
            password: "correct horse battery staple".to_string(),
            stay_logged_in: false,
        },
    )
    .await
}

// --- the name ------------------------------------------------------------------

#[tokio::test]
async fn no_person_can_register_or_rename_to_a_bots_name_and_other_names_succeed() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state);
    for name in [
        "Zed (bot)",
        "Zed (Bot)",
        "ZED (BOT)",
        "Zed (bot)   ",
        // What only looks like a bot's (71-09; the design authority, 2026-12-14).
        "Zed(bot)",
        "Zed (b\u{3bf}t)",        // Greek omicron
        "Zed\u{ff08}bot\u{ff09}", // full-width brackets
        "Zed\u{a0}(bot)",         // no-break space
        "Zed (bot)\u{200b}",      // zero-width space
        "Zed (B\u{39f}T)",        // Greek capitals
        "Zed (b0t)",
        "Zed (b\u{3c3}t)",
    ] {
        let response = register(&app, name).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name:?}");
        let body = String::from_utf8(
            axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(body.contains("DISPLAY_NAME_TAKEN"), "{name:?}: {body}");
        assert!(body.contains("reserved for a bot"), "{name:?}: {body}");
    }
    // Names that only look like one are people's.
    let mut person = None;
    for name in ["Zed bot", "Bottom", "Robot"] {
        let response = register(&app, name).await;
        assert_eq!(response.status(), StatusCode::OK, "{name:?}");
        person = Some(read_json::<api::PlayerSessionDto>(response).await);
    }
    // Names with brackets that are not a bot's are still refused, as a name
    // may hold no bracket (4.2.5 *Display names*): by that rule, not this one.
    for name in ["Zed (bots)", "(bot)x", "Zed (bot) x"] {
        let response = register(&app, name).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name:?}");
        let body = String::from_utf8(
            axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(body.contains("DISPLAY_NAME_CHARACTERS"), "{name:?}: {body}");
    }

    // A rename is refused in the same way.
    let person = person.unwrap();
    for name in [
        "Yan (bot)",
        "Yan (BOT)  ",
        "Yan(bot)",
        "Yan (b\u{3bf}t)",
        "Yan (\u{392}\u{39f}\u{3a4})",
        "Yan (b0t)",
    ] {
        let response = send_json_auth(
            app.clone(),
            Method::POST,
            "/auth/update-details",
            Some(&person.session_token),
            &api::UpdatePlayerDetailsRequest {
                display_name: Some(name.to_string()),
                email: None,
            },
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{name:?}");
    }
    let response = send_json_auth(
        app,
        Method::POST,
        "/auth/update-details",
        Some(&person.session_token),
        &api::UpdatePlayerDetailsRequest {
            display_name: Some("Yan".to_string()),
            email: None,
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

// --- the list ------------------------------------------------------------------

/// A database at 0008 that rated a person and Greedy.
async fn old_database() -> (sqlx::Pool<sqlx::Sqlite>, TempDatabase) {
    let (pool, file) = pool_at(8).await;
    sqlx::query(
        "insert into players (id, display_name, display_name_folded, email, password_hash,
            created_at, updated_at)
         values ('alice', 'Alice', 'alice', 'a@example.com', 'h', 1, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into player_ratings (subject_kind, subject_id, rating, games_rated, updated_at)
         values ('engine', 'greedy-v1', 1612.25, 7, 70)",
    )
    .execute(&pool)
    .await
    .unwrap();
    (pool, file)
}

#[tokio::test]
async fn a_listed_bot_finds_the_account_the_migration_made_with_its_ratings() {
    let (pool, file) = old_database().await;
    pool.close().await;
    let state = start_with(&file.url(), Some("greedy-v1 (bot)=greedy-v1:1"))
        .await
        .expect("the list is run");
    let bot = state.bot_list.named("greedy-v1").expect("greedy is listed");
    assert_eq!(bot.display_name, "greedy-v1 (bot)");
    assert_eq!(bot.engine_id, "greedy-v1");
    let rating: (f64, i64) = sqlx::query_as(
        "select rating, games_rated from player_ratings where player_id = ?1 and edition = 'official'",
    )
    .bind(&bot.account.0)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(rating, (1612.25, 7));
    assert_eq!(state.bot_list.bots().len(), 1);
    // One account, not a second made beside it.
    let accounts: i64 =
        sqlx::query_scalar("select count(*) from players where display_name like '%(bot)'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(accounts, 1);
}

#[tokio::test]
async fn a_list_that_cannot_be_run_stops_the_server_naming_the_setting() {
    let (pool, file) = old_database().await;
    pool.close().await;
    let url = file.url();
    for (setting, says) in [
        ("nobody (bot)=greedy-v1", "no account named 'nobody (bot)'"),
        ("greedy-v1 (bot)=no-such-engine", "no-such-engine"),
        ("greedy-v1 (bot)=greedy-v1:0", "level 0"),
        ("greedy-v1 (bot)=greedy-v1:2", "level 2"),
        ("Alice", "ends in ' (bot)'"),
        ("greedy-v1 (bot);greedy-v1 (bot)", "more than once"),
    ] {
        let text = refused(&url, setting).await;
        assert!(text.contains(BOTS_SETTING), "{setting:?}: {text}");
        assert!(text.contains(says), "{setting:?}: {text}");
    }
    // The refusals left the database as it was.
    let pool = persistence::connect(&url).await.unwrap();
    let accounts: i64 = sqlx::query_scalar("select count(*) from players where email is null")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        accounts, 1,
        "only the migration's account: nothing was made"
    );
}

#[tokio::test]
async fn a_bot_with_no_level_in_the_list_plays_at_the_engines_default() {
    let (pool, file) = old_database().await;
    pool.close().await;
    let named = start_with(&file.url(), Some("greedy-v1 (bot)"))
        .await
        .unwrap();
    let engine = named.engines.find("greedy-v1").unwrap();
    let bot = named.bot_list.named("greedy-v1").unwrap();
    assert_eq!(bot.level, engine.default_level());
    // Greedy has one level, so the default and the top are level 1.
    assert_eq!(engine.max_level().0, 1);
    assert_eq!(bot.level.0, 1);

    // Unset, every engine the build carries is run at its default.
    let state = create_test_state(&test_database_url()).await;
    assert_eq!(state.bot_list.bots().len(), state.engines.engines.len());
}

#[tokio::test]
async fn a_listed_bots_account_cannot_be_deleted_and_a_persons_can() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let bot = state.bot_list.named("greedy-v1").unwrap().account.0.clone();
    let response = send_admin::<()>(
        app.clone(),
        Method::DELETE,
        &format!("/admin/users/{bot}"),
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = String::from_utf8(
        axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(body.contains("ACCOUNT_IS_LISTED_BOT"), "{body}");
    assert!(
        persistence::get_player_by_id(&state.db, &bot)
            .await
            .unwrap()
            .is_some()
    );

    let alice = register_player(app.clone(), "Alice").await;
    super::tests::log_out(app.clone(), &alice.session_token).await;
    let response = send_admin::<()>(
        app,
        Method::DELETE,
        &format!("/admin/users/{}", alice.player_id),
        loopback_peer(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

// --- the seat and the rating ---------------------------------------------------

#[tokio::test]
async fn an_engine_seat_is_held_by_the_bots_account() {
    let state = create_test_state(&test_database_url()).await;
    let (created, _) =
        super::tests_game_lock::another_game(build_router(state.clone()), "Ada").await;
    let game = state.read_game(&created.id).await.unwrap();
    let seat = game
        .seats()
        .iter()
        .find(|seat| seat.kind == api::SeatKind::Engine)
        .unwrap();
    assert_eq!(seat.holder(), Some(greedy_account(&state).as_str()));
    let stored: Option<String> = sqlx::query_scalar(
        "select player_id from game_participants where game_id = ?1 and seat_number = ?2",
    )
    .bind(&created.id)
    .bind(seat.number as i64)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(stored, Some(greedy_account(&state)));
}

/// A saved game whose seats are all `account`'s, finished, with the first seat
/// ahead on score, then rated.
async fn rate_game_of_one_bot(state: &AppState, game_id: &str, seats: usize) {
    let account = greedy_account(state);
    let rules = rules_shared::VariantRules::official();
    let mut game = GameSession::new(
        game_id.to_string(),
        (0..seats)
            .map(|_| {
                Seat::claimed(
                    Some(PlayerId(account.clone())),
                    "Greedy".to_string(),
                    api::SeatKind::Engine,
                    Some("greedy-v1".to_string()),
                )
            })
            .collect(),
        None,
        7,
        rules,
        0,
    );
    persistence::save_game(&state.db, &game).await.unwrap();
    game.put_in_play();
    game.status = api::GameStatus::Finished;
    game.ended_at = Some(1_000);
    for (index, seat) in game.seats_mut().iter_mut().enumerate() {
        seat.set_score(100 - 10 * index as i32);
    }
    let mut tx = state.db.begin().await.unwrap();
    crate::stats::settle_ratings(&mut tx, &game, 1_000)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn one_bot_holding_every_seat_shares_one_account_and_nets_zero() {
    let state = create_test_state(&test_database_url()).await;
    let account = greedy_account(&state);
    rate_game_of_one_bot(&state, "solo-1", 3).await;
    rate_game_of_one_bot(&state, "solo-2", 2).await;

    let rows: Vec<(String, f64, i64)> = sqlx::query_as(
        "select edition, rating, games_rated from player_ratings where player_id = ?1",
    )
    .bind(&account)
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "one rating for the account and the edition: {rows:?}"
    );
    assert!((rows[0].1 - 1500.0).abs() < 1e-9, "it nets zero: {rows:?}");
    assert_eq!(rows[0].2, 2, "each game counts once, not once a seat");
    let history: i64 =
        sqlx::query_scalar("select count(*) from rating_history where player_id = ?1")
            .bind(&account)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(history, 2, "one history row for each game");
}

#[tokio::test]
async fn deleting_a_game_keeps_its_rating_points_with_no_game() {
    let state = create_test_state(&test_database_url()).await;
    rate_game_of_one_bot(&state, "gone", 2).await;
    let before = crate::stats::get_rating_history(&state.db, "engine", "greedy-v1")
        .await
        .unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].game_id.as_deref(), Some("gone"));

    assert!(persistence::delete_game(&state.db, "gone").await.unwrap());
    let after = crate::stats::get_rating_history(&state.db, "engine", "greedy-v1")
        .await
        .unwrap();
    assert_eq!(after.len(), 1, "the point is kept");
    assert_eq!(after[0].game_id, None);
    let json = serde_json::to_value(&after[0]).unwrap();
    assert!(json["game_id"].is_null(), "{json}");
}

// --- naming a bot for a seat ---------------------------------------------------

/// A seat names its bot as the client sends it (`NewSeatDto::Bot` carrying the
/// engine's id) as well as by the account's id, and `POST /games` names it the
/// same way: one function resolves both (`BotList::find_for_seat`).
#[tokio::test]
async fn a_bot_seat_added_by_the_engines_id_is_held_by_the_bots_account() {
    // The names a client may use for one seat.
    for name in ["greedy-v1", "Greedy-V1", "by account"] {
        let state = create_test_state(&test_database_url()).await;
        let app = build_router(state.clone());
        let account = greedy_account(&state);
        let name = if name == "by account" {
            account.clone()
        } else {
            name.to_string()
        };
        let waiting = super::tests::create_two_human_game_waiting(app.clone()).await;
        accepted(
            send_add_seat(
                app.clone(),
                &waiting.alice.session_token,
                &waiting.game.id,
                NewSeatDto::Bot {
                    player_id: name.clone(),
                },
            )
            .await,
        )
        .await;
        let game = state.read_game(&waiting.game.id).await.unwrap();
        let seat = &game.seats()[2];
        assert_eq!(seat.kind, api::SeatKind::Engine, "{name}");
        assert_eq!(seat.engine_id.as_deref(), Some("greedy-v1"), "{name}");
        assert_eq!(seat.holder(), Some(account.as_str()), "{name}");
    }
}

#[tokio::test]
async fn a_bot_seat_naming_no_listed_bot_is_refused_by_both_routes() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let waiting = super::tests::create_two_human_game_waiting(app.clone()).await;
    let error = super::tests_send::refused(
        send_add_seat(
            app.clone(),
            &waiting.alice.session_token,
            &waiting.game.id,
            NewSeatDto::Bot {
                player_id: "nobody-v9".to_string(),
            },
        )
        .await,
        404,
        Reason::PlayerNotFound,
    )
    .await;
    assert_eq!(error.sentence(), "No bot named 'nobody-v9' is run here");

    let create = |app: Router, token: String, engine_id: Option<String>| async move {
        send_json_auth(
            app,
            Method::POST,
            "/games",
            Some(&token),
            &api::CreateGameRequest {
                seats: vec![
                    api::CreateSeatRequest {
                        kind: api::SeatKind::Human,
                        display_name: "Alice".to_string(),
                        engine_id: None,
                        claim: Some(api::SeatClaim::Creator),
                    },
                    api::CreateSeatRequest {
                        kind: api::SeatKind::Engine,
                        display_name: "Bot".to_string(),
                        engine_id,
                        claim: None,
                    },
                ],
                seed: Some(1),
                variant: None,
                language: None,
                board_layout: None,
                move_time_limit_seconds: None,
                start: false,
            },
        )
        .await
    };
    let token = waiting.alice.session_token.clone();
    let error = super::tests_send::refused(
        create(app.clone(), token.clone(), Some("nobody-v9".to_string())).await,
        404,
        Reason::PlayerNotFound,
    )
    .await;
    assert_eq!(error.sentence(), "No bot named 'nobody-v9' is run here");

    // A bot's account id names it here too, as it does for `seat_added`.
    let by_account = create(app.clone(), token.clone(), Some(greedy_account(&state))).await;
    assert_eq!(by_account.status(), StatusCode::OK);

    // With no bot run here, a seat that names none has none to get.
    let mut none = state.clone();
    none.bot_list = Arc::new(BotList::default());
    let error = super::tests_send::refused(
        create(build_router(none), token, None).await,
        404,
        Reason::PlayerNotFound,
    )
    .await;
    assert_eq!(error.sentence(), "No bot is run here");
}

fn create_naming(name: &str) -> api::CreateGameRequest {
    api::CreateGameRequest {
        seats: vec![
            api::CreateSeatRequest {
                kind: api::SeatKind::Human,
                display_name: "Alice".to_string(),
                engine_id: None,
                claim: Some(api::SeatClaim::Creator),
            },
            api::CreateSeatRequest {
                kind: api::SeatKind::Human,
                display_name: "Invitee".to_string(),
                engine_id: None,
                claim: Some(api::SeatClaim::Named {
                    display_name: name.to_string(),
                }),
            },
        ],
        seed: Some(1),
        variant: None,
        language: None,
        board_layout: None,
        move_time_limit_seconds: None,
        start: false,
    }
}

async fn invitation_rows(state: &AppState) -> i64 {
    sqlx::query_scalar("select count(*) from game_invitations")
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// 71-04, *How a seat is filled*: a seat by name that names a bot the server
/// runs is that bot's seat, claimed, with no invitation sent, as a bot seat
/// added by the bot's name is: the same player, display name and engine. Both
/// routes, whatever the case of the name.
#[tokio::test]
async fn a_seat_named_for_a_listed_bot_is_its_bot_seat_claimed_with_no_invitation() {
    for name in ["greedy-v1 (bot)", "Greedy-V1 (Bot)", " greedy-v1 (bot) "] {
        let state = create_test_state(&test_database_url()).await;
        let app = build_router(state.clone());
        let account = greedy_account(&state);

        // What a bot seat added by the bot's name gives, to compare with.
        let waiting = super::tests::create_two_human_game_waiting(app.clone()).await;
        let token = waiting.alice.session_token.clone();
        accepted(
            send_add_seat(
                app.clone(),
                &token,
                &waiting.game.id,
                NewSeatDto::Bot {
                    player_id: "greedy-v1".to_string(),
                },
            )
            .await,
        )
        .await;
        accepted(
            send_add_seat(
                app.clone(),
                &token,
                &waiting.game.id,
                NewSeatDto::ByName {
                    display_name: name.to_string(),
                },
            )
            .await,
        )
        .await;
        let game = state.read_game(&waiting.game.id).await.unwrap();
        let (as_bot, by_name) = (&game.seats()[2], &game.seats()[3]);
        assert_eq!(by_name.state, SeatState::Claimed, "{name}");
        assert_eq!(by_name.kind, api::SeatKind::Engine, "{name}");
        assert_eq!(by_name.engine_id.as_deref(), Some("greedy-v1"), "{name}");
        assert_eq!(by_name.holder(), Some(account.as_str()), "{name}");
        assert_eq!(by_name.display_name, as_bot.display_name, "{name}");
        assert!(by_name.invitation.is_none(), "{name}");
        assert!(by_name.invited_email().is_none(), "{name}");

        // And at creation.
        let rows = invitation_rows(&state).await;
        let created: api::game::GameStateDto = super::tests::read_json(
            send_json_auth(
                app.clone(),
                Method::POST,
                "/games",
                Some(&token),
                &create_naming(name),
            )
            .await,
        )
        .await;
        let made = state.read_game(&created.id).await.unwrap();
        let seat = &made.seats()[1];
        assert_eq!(seat.state, SeatState::Claimed, "{name}");
        assert_eq!(seat.kind, api::SeatKind::Engine, "{name}");
        assert_eq!(seat.engine_id.as_deref(), Some("greedy-v1"), "{name}");
        assert_eq!(seat.holder(), Some(account.as_str()), "{name}");
        assert_eq!(seat.display_name, as_bot.display_name, "{name}");
        assert!(seat.invitation.is_none(), "{name}");
        assert_eq!(invitation_rows(&state).await, rows, "no invitation row");
    }
}

/// The game with a bot named by name starts, and the bot plays its turn as a
/// bot seat does, on both routes.
#[tokio::test]
async fn a_bot_seated_by_name_plays_its_turn() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    let alice = super::tests::register_player(app.clone(), "Alice").await;
    let token = alice.session_token.clone();

    // At creation.
    let created: api::game::GameStateDto = super::tests::read_json(
        send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&token),
            &create_naming("greedy-v1 (bot)"),
        )
        .await,
    )
    .await;
    // By a seat added to a game of Alice's alone.
    let mut one = create_naming("Alice");
    one.seats.truncate(1);
    one.seats.push(api::CreateSeatRequest {
        kind: api::SeatKind::Human,
        display_name: "Open".to_string(),
        engine_id: None,
        claim: Some(api::SeatClaim::Open),
    });
    let added: api::game::GameStateDto = super::tests::read_json(
        send_json_auth(app.clone(), Method::POST, "/games", Some(&token), &one).await,
    )
    .await;
    accepted(
        send_add_seat(
            app.clone(),
            &token,
            &added.id,
            NewSeatDto::ByName {
                display_name: "greedy-v1 (bot)".to_string(),
            },
        )
        .await,
    )
    .await;
    // The open seat has no taker: withdraw it so the game can start.
    accepted(send_withdraw(app.clone(), &token, &added.id, 1).await).await;

    for id in [&created.id, &added.id] {
        accepted(send_start(app.clone(), &token, id).await).await;
        let seat = state
            .read_game(id)
            .await
            .unwrap()
            .seats()
            .iter()
            .find(|seat| seat.kind == api::SeatKind::Engine)
            .unwrap()
            .id;
        assert!(state.bots.is_running(id, seat));
        super::tests_bots::play_seat_zero_until(&state, id, &token, "the bot has moved", |game| {
            game.moves.iter().any(|record| record.seat_number != 0)
        })
        .await;
    }
}

/// A bot's account the list does not name is refused with 400 on both routes,
/// naming the account, and nothing is made or added. A person's name still
/// succeeds.
#[tokio::test]
async fn a_seat_named_for_an_unlisted_bots_account_is_refused_by_both_routes() {
    let state = create_test_state(&test_database_url()).await;
    let app = build_router(state.clone());
    persistence::create_bot_player(&state.db, "unlisted", "Fred (bot)")
        .await
        .unwrap();
    let waiting = super::tests::create_two_human_game_waiting(app.clone()).await;
    let token = waiting.alice.session_token.clone();
    let seats_before = state
        .read_game(&waiting.game.id)
        .await
        .unwrap()
        .seats()
        .len();
    let games_before: i64 = sqlx::query_scalar("select count(*) from games")
        .fetch_one(&state.db)
        .await
        .unwrap();

    for name in ["Fred (bot)", "FRED (BOT)"] {
        let error = super::tests_send::refused(
            send_add_seat(
                app.clone(),
                &token,
                &waiting.game.id,
                NewSeatDto::ByName {
                    display_name: name.to_string(),
                },
            )
            .await,
            400,
            Reason::BotNotInvitable,
        )
        .await;
        assert!(error.sentence().contains(name), "{}", error.sentence());
        assert!(
            error.sentence().contains("no bot run here"),
            "{}",
            error.sentence()
        );

        let created = send_json_auth(
            app.clone(),
            Method::POST,
            "/games",
            Some(&token),
            &create_naming(name),
        )
        .await;
        super::tests_send::refused(created, 400, Reason::BotNotInvitable).await;
    }
    assert_eq!(
        state
            .read_game(&waiting.game.id)
            .await
            .unwrap()
            .seats()
            .len(),
        seats_before
    );
    let games_after: i64 = sqlx::query_scalar("select count(*) from games")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(games_after, games_before);

    // A person by name still succeeds on `seat_added`.
    accepted(
        send_add_seat(
            app.clone(),
            &token,
            &waiting.game.id,
            NewSeatDto::ByName {
                display_name: "Bob".to_string(),
            },
        )
        .await,
    )
    .await;
}

/// A row is a bot's by its credentials, so a person who bears a bot's name is
/// no bot's account to the list that is set (G4), to the list that is unset,
/// or to the rating that is read for an engine.
#[tokio::test]
async fn a_person_bearing_a_bots_name_is_no_bots_account_to_the_list_or_the_ratings() {
    // The list that is set.
    let state = create_test_state(&test_database_url()).await;
    sqlx::query(
        "insert into players (id, display_name, display_name_folded, email, password_hash,
            created_at, updated_at)
         values ('dora', 'Dora (bot)', 'dora (bot)', 'd@example.com', 'h', 1, 1)",
    )
    .execute(&state.db)
    .await
    .unwrap();
    let error = BotList::resolve(Some("Dora (bot)=greedy-v1"), &state.db, &state.engines)
        .await
        .expect_err("a person is no bot's account");
    assert!(
        error.to_string().contains("no account named 'Dora (bot)'"),
        "{error}"
    );

    // The list that is unset: Greedy's account is a person's.
    let greedy = greedy_account(&state);
    sqlx::query("update players set email = 'g@example.com', password_hash = 'h' where id = ?1")
        .bind(&greedy)
        .execute(&state.db)
        .await
        .unwrap();
    let error = BotList::resolve(None, &state.db, &state.engines)
        .await
        .expect_err("the account is a person's");
    assert!(matches!(error, BotListError::NotABot { .. }), "{error}");
    assert!(error.to_string().contains(BOTS_SETTING), "{error}");

    // The rating read for the engine: the person's is not Greedy's.
    sqlx::query(
        "insert into player_ratings (player_id, edition, rating, games_rated, updated_at)
         values (?1, 'official', 1700, 4, 1)",
    )
    .bind(&greedy)
    .execute(&state.db)
    .await
    .unwrap();
    let stats = crate::stats::get_subject_stats(&state.db, "engine", "greedy-v1")
        .await
        .unwrap();
    assert_eq!((stats.rating, stats.games_rated), (1500.0, 0));
    let history = crate::stats::get_rating_history(&state.db, "engine", "greedy-v1")
        .await
        .unwrap();
    assert!(history.is_empty());

    // The same rows, as a bot's: the engine's rating is found.
    sqlx::query("update players set email = null, password_hash = null where id = ?1")
        .bind(&greedy)
        .execute(&state.db)
        .await
        .unwrap();
    let stats = crate::stats::get_subject_stats(&state.db, "engine", "greedy-v1")
        .await
        .unwrap();
    assert_eq!((stats.rating, stats.games_rated), (1700.0, 4));
}

#[test]
fn a_bots_name_is_matched_in_any_case_and_with_trailing_spaces() {
    for (name, stem) in [
        ("greedy-v1 (bot)", Some("greedy-v1")),
        ("greedy-v1 (Bot)", Some("greedy-v1")),
        ("Fred (BOT)   ", Some("Fred")),
        ("Fred  (bot)", Some("Fred")),
        ("é (bot)", Some("é")),
        ("Fred (bots)", None),
        ("Fred", None),
        ("Bottom", None),
        ("Robot", None),
    ] {
        assert_eq!(persistence::bot_name_stem(name), stem, "{name:?}");
        assert_eq!(
            persistence::is_bot_display_name(name),
            stem.is_some(),
            "is_bot_display_name and the stem agree on {name:?}"
        );
    }
}

/// The one rule (71-09; design authority, 2026-12-14): `g(lower(name))` or
/// `g(upper(name))` ends with `g("(bot)")`, where `g` is NFKC, the confusable
/// skeleton, lower case and no whitespace.
#[test]
fn a_name_that_only_looks_like_a_bots_is_one() {
    for name in [
        "Alice (bot)",
        "Alice(bot)",
        "(bot)",
        "Alice (BOT)",
        "\u{65e5}\u{672c}\u{8a9e}(bot)",
        "Alice (b\u{3bf}t)",        // Greek omicron
        "Alice (b\u{43e}t)",        // Cyrillic o
        "Alice\u{ff08}bot\u{ff09}", // full-width brackets
        "Alice\u{ff08}\u{ff22}\u{ff2f}\u{ff34}\u{ff09}",
        "Alice\u{a0}(bot)",
        "Alice\u{3000}(bot)\u{a0}",
        "Alice (bot)\u{200b}",
        "Alice ( bot )",
        // Capitals that read as other letters than their small ones do.
        "Alice (\u{392}\u{39f}\u{3a4})", // Greek capitals
        "Alice (\u{412}ot)",             // Cyrillic capital Ve
        "Alice (bo\u{422})",             // Cyrillic capital Te
        "Alice (B\u{39f}T)",             // Greek capital omicron
        "Alice (B\u{41e}T)",             // Cyrillic capital o
        "Alice (b0t)",
        // Small letters that read as an `o`, which their capitals do not.
        "Alice (b\u{3c3}t)", // Greek small sigma
        "Alice (b\u{3a3}t)", // Greek capital sigma, which lower-cases to it
        // Whitespace NFKC leaves alone, which the rule removes all the same.
        "Alice\t(bot)",
        "Alice\u{2028}(bot)",
        "Alice\u{1680}(bot)\u{85}",
        "Alice (b\tot)",
    ] {
        assert!(persistence::is_bot_display_name(name), "{name:?}");
    }
    for name in [
        "Bottom",
        "Alice (bots)",
        "Robot",
        "Alice",
        "bot",
        "Alice (bot) x",
        "(bot)x",
    ] {
        assert!(!persistence::is_bot_display_name(name), "{name:?}");
    }
    // A stem is read only from a name written as a bot's account is.
    for name in ["Alice(bot)", "Alice (b\u{3bf}t)", "Alice\u{a0}(bot)"] {
        assert_eq!(persistence::bot_name_stem(name), None, "{name:?}");
    }
}

/// The read of production before 1.0.0 (`server --list-bot-names`) lists every
/// name the rule matches and changes nothing.
#[tokio::test]
async fn the_read_of_bot_names_lists_the_matching_accounts_and_changes_nothing() {
    let (pool, file) = pool_at(9).await;
    for (id, name, credentials) in [
        ("a", "Alice", true),
        ("b", "Bob (b\u{3bf}t)", true),
        ("c", "Cy(bot)", true),
        ("d", "Dee (bots)", true),
        ("e", "Eve (bot)", false),
    ] {
        sqlx::query(
            "insert into players (id, display_name, display_name_folded, email, password_hash,
                created_at, updated_at)
             values (?1, ?2, ?2, iif(?3, ?1 || '@example.com', null), iif(?3, 'h', null), 1, 1)",
        )
        .bind(id)
        .bind(name)
        .bind(credentials)
        .execute(&pool)
        .await
        .unwrap();
    }
    let before: i64 = sqlx::query_scalar("select count(*) from players")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;

    // The URL asks to create and write (`mode=rwc`); the read must still not.
    let bytes_before = std::fs::read(file.path()).unwrap();
    let found = persistence::read_display_name_report(&format!("{}?mode=rwc", file.url()))
        .await
        .unwrap()
        .bot_names;
    assert_eq!(
        std::fs::read(file.path()).unwrap(),
        bytes_before,
        "the database file is unchanged"
    );
    let ids: Vec<&str> = found.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(ids, ["b", "c", "e"]);
    assert_eq!(found[0].1, "Bob (b\u{3bf}t)");
    // The third column says whether the account has credentials: a person, or a bot.
    let credentials: Vec<bool> = found.iter().map(|(_, _, has)| *has).collect();
    assert_eq!(credentials, [true, true, false]);

    // Not migrated, not created, not written: 0009 is still the last, and a
    // path with no database is an error rather than a new file.
    let pool = sqlx::SqlitePool::connect(&file.url()).await.unwrap();
    let version: i64 = sqlx::query_scalar("select max(version) from _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, 9);
    let after: i64 = sqlx::query_scalar("select count(*) from players")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    let missing = std::env::temp_dir().join(format!(
        "tile-lite-elite-none-{}.sqlite3",
        uuid::Uuid::new_v4()
    ));
    assert!(
        persistence::read_display_name_report(&format!("sqlite://{}?mode=rwc", missing.display()))
            .await
            .is_err()
    );
    assert!(!missing.exists(), "no database file was made");
}

#[tokio::test]
async fn a_listed_bot_whose_account_ends_in_bot_in_another_case_is_found_by_its_name() {
    let (pool, file) = pool_at(9).await;
    persistence::create_bot_player(&pool, "fred-id", "Fred (Bot)")
        .await
        .unwrap();
    pool.close().await;
    // The entry's case and trailing spaces differ from the account's own.
    let state = start_with(&file.url(), Some("fred (BOT)  =greedy-v1"))
        .await
        .expect("the entry is well formed");
    let bot = state.bot_list.named("Fred").expect("found by its key");
    assert_eq!(bot.display_name, "Fred (Bot)");
    assert_eq!(bot.key(), "fred");
    // Both routes find it by the account's id as well.
    assert!(state.bot_list.find_for_seat("fred-id").is_some());
    assert!(state.bot_list.find_for_seat("greedy-v1").is_some());
    assert!(state.bot_list.find_for_seat("nobody").is_none());
}

/// An entry with no engine names it by the account's name without ` (bot)`, in
/// any case and with trailing spaces, as the account is named.
#[tokio::test]
async fn an_entry_with_no_engine_takes_it_from_the_name_in_any_case() {
    for setting in ["greedy-v1 (Bot)", "greedy-v1 (BOT)   "] {
        let (pool, file) = old_database().await;
        pool.close().await;
        let state = start_with(&file.url(), Some(setting))
            .await
            .unwrap_or_else(|error| panic!("{setting:?}: {error}"));
        let bot = state.bot_list.named("greedy-v1").expect("greedy is listed");
        assert_eq!(bot.engine_id, "greedy-v1", "{setting:?}");
        assert_eq!(bot.display_name, "greedy-v1 (bot)", "{setting:?}");
    }
}

// --- no password on a bot ------------------------------------------------------

#[tokio::test]
async fn an_admin_cannot_set_a_password_on_a_bots_account() {
    let url = test_database_url();
    let state = create_test_state(&url).await;
    let app = build_router(state.clone());
    let bot = greedy_account(&state);
    let response = send_admin(
        app,
        Method::POST,
        &format!("/admin/users/{bot}/reset-password"),
        loopback_peer(),
        Some(&api::AdminResetPasswordRequest {
            new_password: "brand-new-password".to_string(),
        }),
    )
    .await;
    let error = super::tests_send::refused(response, 400, Reason::BotHasNoPassword).await;
    assert_eq!(
        error.sentence(),
        "That account is a bot's and has no password"
    );

    // The row still reads as a bot's, with no password.
    let row = persistence::get_player_by_id(&state.db, &bot)
        .await
        .expect("the row still reads")
        .expect("and is there");
    assert!(row.is_bot());
    let hash: Option<String> =
        sqlx::query_scalar("select password_hash from players where id = ?1")
            .bind(&bot)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(hash, None);

    // The server still starts with the bot listed.
    start_with(&url, Some("greedy-v1 (bot)"))
        .await
        .expect("the server starts");
}

/// The calls that set a password, the reset route's among them, write no hash on
/// a row with no email either, so no caller can put one there.
#[tokio::test]
async fn the_persistence_calls_write_no_password_hash_on_a_row_with_no_email() {
    let state = create_test_state(&test_database_url()).await;
    let bot = greedy_account(&state);
    assert!(
        !persistence::update_player_password(&state.db, &bot, "$argon2id$x")
            .await
            .unwrap(),
        "no row was changed"
    );
    assert!(
        !persistence::reset_player_password_and_end_sessions(&state.db, &bot, "$argon2id$x")
            .await
            .unwrap(),
        "no row was changed"
    );
    let hash: Option<String> =
        sqlx::query_scalar("select password_hash from players where id = ?1")
            .bind(&bot)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(hash, None);
    assert!(
        persistence::get_player_by_id(&state.db, &bot)
            .await
            .unwrap()
            .unwrap()
            .is_bot()
    );

    let alice = register_player(build_router(state.clone()), "Alice").await;
    assert!(
        persistence::update_player_password(&state.db, &alice.player_id, "$argon2id$y")
            .await
            .unwrap(),
        "a person's password is set"
    );
}
