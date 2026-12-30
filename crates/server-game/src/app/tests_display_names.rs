//! The display-name pipeline at the API and in the database: what registration,
//! rename, login and search do with a name (#363; 4.2.5 *Display names*).

use super::tests::{create_test_state, test_database_url};
use super::*;
use crate::persistence;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request};
use serde_json::{Value, json};
use tower::util::ServiceExt;

async fn call(app: &Router, uri: &str, token: Option<&str>, body: Value) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn search(app: &Router, token: &str, q: &str) -> Vec<String> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/players/search?q={}", q.replace(' ', "%20")))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn register(app: &Router, name: &str, n: u32) -> (StatusCode, Value) {
    call(
        app,
        "/auth/register",
        None,
        json!({"display_name": name, "email": format!("p{n}@example.com"),
               "password": "pw-pw-pw", "stay_logged_in": false}),
    )
    .await
}

async fn fresh() -> (Router, AppState) {
    let state = create_test_state(&test_database_url()).await;
    (build_router(state.clone()), state)
}

#[tokio::test]
async fn an_invisible_character_is_removed_and_the_name_is_stored_without_it() {
    let (app, state) = fresh().await;
    let (status, body) = register(&app, "Bob\u{200b}", 1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["display_name"], "Bob");
    let stored: String = sqlx::query_scalar("select display_name from players")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(stored, "Bob");
}

#[tokio::test]
async fn registering_and_renaming_map_before_storing() {
    let (app, _) = fresh().await;
    let (_, body) = register(&app, "  Mary\u{00a0}\u{00a0}Jane  ", 1).await;
    assert_eq!(body["display_name"], "Mary Jane");
    let token = body["session_token"].as_str().unwrap().to_string();
    let (status, body) = call(
        &app,
        "/auth/update-details",
        Some(&token),
        json!({"display_name": "  Mary\u{200d} Ann "}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["display_name"], "Mary Ann");
}

#[tokio::test]
async fn a_name_that_is_bob_once_invisible_characters_are_removed_is_taken() {
    let (app, _) = fresh().await;
    assert_eq!(register(&app, "Bob", 1).await.0, StatusCode::OK);
    let (status, body) = register(&app, "Bob\u{200b}", 2).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["reason"], "DISPLAY_NAME_TAKEN");
    let (status, body) = register(&app, "ｂｏｂ", 3).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["reason"], "DISPLAY_NAME_TAKEN",
        "full-width folds to Bob"
    );
}

#[tokio::test]
async fn a_refusal_names_the_rule_and_reads_its_limits_from_the_settings() {
    let (app, _) = fresh().await;
    let min = api::settings::DISPLAY_NAME_MIN_GRAPHEMES;
    let max = api::settings::DISPLAY_NAME_MAX_GRAPHEMES;
    let cases: [(String, &str, Option<String>); 8] = [
        (
            "a".into(),
            "DISPLAY_NAME_LENGTH",
            Some(format!("{min} to {max}")),
        ),
        ("a\u{200b}".into(), "DISPLAY_NAME_LENGTH", None),
        ("a".repeat(max + 1), "DISPLAY_NAME_LENGTH", None),
        ("Bo😀b".into(), "DISPLAY_NAME_CHARACTERS", None),
        ("Bob@x".into(), "DISPLAY_NAME_CHARACTERS", None),
        (
            "--".into(),
            "DISPLAY_NAME_CHARACTERS",
            Some("letter or digit".into()),
        ),
        ("Admin".into(), "DISPLAY_NAME_RESERVED", None),
        ("ａｄｍｉｎ".into(), "DISPLAY_NAME_RESERVED", None),
    ];
    for (n, (name, reason, message)) in cases.into_iter().enumerate() {
        let (status, body) = register(&app, &name, n as u32).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
        assert_eq!(body["reason"], reason, "{name:?}: {body}");
        if let Some(message) = message {
            assert!(
                body["message"].as_str().unwrap().contains(&message),
                "{body}"
            );
        }
    }
    // The bot rule is ACC-7's, unchanged: reserved for a bot, `DISPLAY_NAME_TAKEN`.
    let (_, body) = register(&app, "Zed(b\u{200b}ot)", 20).await;
    assert_eq!(body["reason"], "DISPLAY_NAME_TAKEN");
    assert_eq!(body["message"], "That User ID is reserved for a bot");
}

#[tokio::test]
async fn the_same_refusals_happen_on_a_rename() {
    let (app, _) = fresh().await;
    let (_, body) = register(&app, "Carol", 1).await;
    let token = body["session_token"].as_str().unwrap();
    for (name, reason) in [
        ("x", "DISPLAY_NAME_LENGTH"),
        ("Car@ol", "DISPLAY_NAME_CHARACTERS"),
        ("Staff", "DISPLAY_NAME_RESERVED"),
    ] {
        let (status, body) = call(
            &app,
            "/auth/update-details",
            Some(token),
            json!({"display_name": name}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(body["reason"], reason, "{name}");
    }
}

#[tokio::test]
async fn login_maps_and_folds_the_entered_name() {
    let (app, _) = fresh().await;
    register(&app, "John Smith", 1).await;
    for entered in [
        "john smith",
        "JOHN\u{00a0}SMITH",
        "  John   Smith ",
        "ｊｏｈｎ ｓｍｉｔｈ",
        "John\u{200b} Smith",
    ] {
        let (status, body) = call(
            &app,
            "/auth/login",
            None,
            json!({"display_name": entered, "password": "pw-pw-pw", "stay_logged_in": false}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{entered:?}: {body}");
    }
}

#[tokio::test]
async fn a_stored_name_that_breaks_the_rules_still_signs_in() {
    // Grandfathered: the rules apply where a name is set, never to a stored
    // one. Written straight to the table, as a name from before the rules is.
    let (app, state) = fresh().await;
    persistence::create_player(
        &state.db,
        "old-id",
        "Zed\u{200b}@x",
        "zed@example.com",
        &super::auth::hash_password("pw-pw-pw").unwrap(),
    )
    .await
    .unwrap();
    for entered in ["Zed\u{200b}@x", "zed@x"] {
        let (status, body) = call(
            &app,
            "/auth/login",
            None,
            json!({"display_name": entered, "password": "pw-pw-pw", "stay_logged_in": false}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{entered:?}: {body}");
    }
}

/// A grandfathered account, written straight to the table as one from before the
/// rules is, signed in; returns its session token.
async fn grandfathered(app: &Router, state: &AppState, name: &str) -> String {
    persistence::create_player(
        &state.db,
        "old-id",
        name,
        "old@example.com",
        &super::auth::hash_password("pw-pw-pw").unwrap(),
    )
    .await
    .unwrap();
    let (status, body) = call(
        app,
        "/auth/login",
        None,
        json!({"display_name": name, "password": "pw-pw-pw", "stay_logged_in": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{name:?}: {body}");
    body["session_token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn an_account_whose_stored_name_breaks_the_rules_can_change_its_email() {
    // The form always sends the current name with a changed email. A stored
    // name of one character (too short) or holding a zero-width space (which
    // mapping would remove) is not a rename, so it is not held to the rules.
    for name in ["J", "Zed\u{200b}", "Ad@min", "Staff"] {
        let (app, state) = fresh().await;
        let token = grandfathered(&app, &state, name).await;
        let (status, body) = call(
            &app,
            "/auth/update-details",
            Some(&token),
            json!({"display_name": name, "email": "new@example.com"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{name:?}: {body}");
        assert_eq!(body["display_name"], name, "stored name unchanged");
        assert_eq!(body["email"], "new@example.com");
        let stored: String = sqlx::query_scalar("select display_name from players")
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(stored, name);
    }
}

#[tokio::test]
async fn sending_the_stored_name_alone_is_not_a_rename_and_is_accepted() {
    let (app, state) = fresh().await;
    let token = grandfathered(&app, &state, "J").await;
    let (status, body) = call(
        &app,
        "/auth/update-details",
        Some(&token),
        json!({"display_name": "J"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["display_name"], "J");
}

#[tokio::test]
async fn the_read_before_the_deploy_labels_a_typographic_mark_as_a_mapping_change() {
    use crate::persistence::game_log_tests::pool_at;
    let (pool, file) = pool_at(10).await;
    insert(&pool, "a", "O\u{2019}Brien", "o'brien", true).await;
    pool.close().await;
    let report = persistence::read_display_name_report(&format!("{}?mode=rwc", file.url()))
        .await
        .unwrap();
    assert_eq!(report.rule_breaking.len(), 1);
    let label = &report.rule_breaking[0].2;
    assert!(
        label.contains("typographic marks") && !label.contains("irregular"),
        "{label}"
    );
}

#[tokio::test]
async fn a_grandfathered_account_renaming_to_another_name_is_held_to_the_rules() {
    let (app, state) = fresh().await;
    let token = grandfathered(&app, &state, "J").await;
    for (name, reason) in [
        ("K", "DISPLAY_NAME_LENGTH"),
        ("Ad@min", "DISPLAY_NAME_CHARACTERS"),
    ] {
        let (status, body) = call(
            &app,
            "/auth/update-details",
            Some(&token),
            json!({"display_name": name, "email": "new@example.com"}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(body["reason"], reason, "{name}");
    }
    let (status, body) = call(
        &app,
        "/auth/update-details",
        Some(&token),
        json!({"display_name": "Jay"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["display_name"], "Jay");
}

#[tokio::test]
async fn a_typographic_apostrophe_is_stored_as_the_plain_one() {
    let (app, state) = fresh().await;
    let (status, body) = register(&app, "O\u{2019}Brien", 1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["display_name"], "O'Brien");
    let stored: String = sqlx::query_scalar("select display_name from players")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(stored, "O'Brien");
    // Typed either way, it is the one name.
    assert_eq!(
        register(&app, "O'Brien", 2).await.1["reason"],
        "DISPLAY_NAME_TAKEN"
    );
}

#[tokio::test]
async fn a_chain_of_code_points_is_refused_as_length_with_the_cap_read_from_the_settings() {
    let (app, _) = fresh().await;
    let (status, body) = register(&app, &format!("a{}", "\u{1100}".repeat(5003)), 1).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["reason"], "DISPLAY_NAME_LENGTH");
    assert_eq!(
        body["violations"][0]["field"], "display_name",
        "one entry per request field at fault: {body}"
    );
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains(&format!("{}", api::settings::DISPLAY_NAME_MAX_CODE_POINTS)),
        "{body}"
    );
}

#[tokio::test]
async fn a_hangul_filler_is_removed_not_kept_as_a_letter() {
    let (app, _) = fresh().await;
    let (status, body) = register(&app, "Bob\u{3164}", 1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["display_name"], "Bob");
    let (_, body) = register(&app, "\u{3164}\u{ffa0}", 2).await;
    assert_eq!(
        body["reason"], "DISPLAY_NAME_LENGTH",
        "nothing is left of it"
    );
}

#[tokio::test]
async fn search_folds_the_prefix_and_returns_the_name_as_stored() {
    let (app, _) = fresh().await;
    let (_, body) = register(&app, "JOSÉ Garcia", 1).await;
    let token = body["session_token"].as_str().unwrap().to_string();
    register(&app, "Joan", 2).await;
    for q in [
        "josé",
        "JOSÉ",
        "Jose\u{0301}",
        "ｊｏｓé",
        "josé g",
        "jo\u{200b}sé",
    ] {
        assert_eq!(search(&app, &token, q).await, ["JOSÉ Garcia"], "{q:?}");
    }
    assert_eq!(search(&app, &token, "jo").await, ["JOSÉ Garcia", "Joan"]);
    assert_eq!(search(&app, &token, "\u{200b}").await, Vec::<String>::new());
    // A `%` or `_` in the prefix is a character, not a wildcard.
    assert_eq!(search(&app, &token, "j_").await, Vec::<String>::new());
}

#[tokio::test]
async fn lookup_by_name_maps_and_folds() {
    let (app, state) = fresh().await;
    register(&app, "Dana Lee", 1).await;
    let found = persistence::get_player_by_name(&state.db, " DANA\u{00a0}lee\u{200b}")
        .await
        .unwrap();
    assert!(found.is_some());
}

// ---- the start-up rebuild of the fold ---------------------------------------

async fn insert(pool: &sqlx::SqlitePool, id: &str, name: &str, folded: &str, person: bool) {
    sqlx::query(
        "insert into players (id, display_name, display_name_folded, email, password_hash,
            created_at, updated_at)
         values (?1, ?2, ?3, iif(?4, ?1 || '@example.com', null), iif(?4, 'h', null), 1, 1)",
    )
    .bind(id)
    .bind(name)
    .bind(folded)
    .bind(person)
    .execute(pool)
    .await
    .unwrap();
}

async fn folds(pool: &sqlx::SqlitePool) -> Vec<(String, String)> {
    sqlx::query_as("select id, display_name_folded from players order by id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_clean_rebuild_gives_every_row_the_new_fold_and_a_second_changes_nothing() {
    let (app, state) = fresh().await;
    drop(app);
    // Folded as the old fold (NFC then lower case) left them.
    insert(&state.db, "a", "Ｊｏｈｎ", "ｊｏｈｎ", true).await;
    insert(&state.db, "b", "Straße", "stale", true).await;
    insert(&state.db, "c", "Dee\u{00a0}Lee", "dee\u{00a0}lee", true).await;
    // Two rows swap values: each new fold is the other's old one.
    insert(&state.db, "d", "xy", "yz", true).await;
    insert(&state.db, "e", "yz", "xy", true).await;
    let changed = persistence::rebuild_display_name_folds(&state.db)
        .await
        .unwrap();
    assert_eq!(changed, 5, "every row's fold changed");
    let mine: Vec<(String, String)> = folds(&state.db)
        .await
        .into_iter()
        .filter(|(id, _)| id.len() == 1)
        .collect();
    assert_eq!(
        mine,
        [
            ("a", "john"),
            ("b", "straße"),
            ("c", "dee lee"),
            ("d", "xy"),
            ("e", "yz")
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert_eq!(
        persistence::rebuild_display_name_folds(&state.db)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn a_collision_under_the_new_fold_stops_the_rebuild_with_the_ids_and_changes_nothing() {
    let (_, state) = fresh().await;
    insert(&state.db, "id-one", "john", "john", true).await;
    insert(&state.db, "id-two", "ｊｏｈｎ", "ｊｏｈｎ", true).await;
    insert(&state.db, "id-three", "Ａｎｎ", "ａｎｎ", true).await;
    let before = folds(&state.db).await;
    let error = persistence::rebuild_display_name_folds(&state.db)
        .await
        .expect_err("two accounts fold to one name");
    let message = error.to_string();
    assert!(
        message.contains("id-one") && message.contains("id-two"),
        "{message}"
    );
    assert!(!message.contains("id-three"), "{message}");
    assert!(
        message.contains("4.3.6 §5") && message.contains("wrote nothing"),
        "the error points to the remedy and says what it wrote: {message}"
    );
    assert_eq!(folds(&state.db).await, before, "nothing was changed");
}

#[tokio::test]
async fn the_read_before_the_deploy_lists_collisions_and_rule_breaking_names_and_changes_nothing() {
    use crate::persistence::game_log_tests::pool_at;
    let (pool, file) = pool_at(10).await;
    insert(&pool, "a", "john", "john", true).await;
    insert(&pool, "b", "ｊｏｈｎ", "ｊｏｈｎ", true).await;
    insert(&pool, "c", "Zed\u{200b}", "zed\u{200b}", true).await;
    insert(&pool, "d", "Fine Name", "fine name", true).await;
    insert(&pool, "e", "Greedy (bot)", "greedy (bot)", false).await;
    insert(&pool, "f", "Ad@min", "ad@min", true).await;
    pool.close().await;
    let bytes = std::fs::read(file.path()).unwrap();
    let report = persistence::read_display_name_report(&format!("{}?mode=rwc", file.url()))
        .await
        .unwrap();
    assert_eq!(std::fs::read(file.path()).unwrap(), bytes, "read only");
    assert_eq!(report.collisions, [["a", "b"]]);
    let broken: Vec<&str> = report.rule_breaking.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(broken, ["c", "f"]);
    assert!(!broken.contains(&"e"), "a bot's account is not listed");
}

#[tokio::test]
async fn bot_accounts_are_made_with_bot_names_stored_and_folded_like_any_other() {
    let (_, state) = fresh().await;
    let bot = persistence::create_bot_player(&state.db, "bot-1", "Greedy (bot)")
        .await
        .unwrap();
    assert_eq!(bot.display_name, "Greedy (bot)");
    let folded: String =
        sqlx::query_scalar("select display_name_folded from players where id = 'bot-1'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(folded, "greedy (bot)");
}
