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
        sqlx::query(&format!("update players set {column} = null where id = ?1"))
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
        sqlx::query(&format!("update players set {column} = 'x' where id = ?1"))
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
    for name in ["Zed (bot)", "Zed (Bot)", "ZED (BOT)", "Zed (bot)   "] {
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
    for name in ["Zed(bot)", "Zed (bots)", "Zed bot", "(bot)x", "Zed (bot) x"] {
        let response = register(&app, name).await;
        assert_eq!(response.status(), StatusCode::OK, "{name:?}");
        person = Some(read_json::<api::PlayerSessionDto>(response).await);
    }

    // A rename is refused in the same way.
    let person = person.unwrap();
    for name in ["Yan (bot)", "Yan (BOT)  "] {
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
