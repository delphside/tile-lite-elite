//! Migration 0009 (71-08, *Migration*; the design authority's answers 1 and 2):
//! foreign keys, the rating key and the bots' accounts. It runs on an empty
//! database and on one populated through 0008, keeps every player, session and
//! rating, deletes every game and what is keyed to it, makes an account for each
//! engine that had ratings, and refuses (leaving the database at 0008) on a
//! player already holding a bot's name, on a trigger or a view, and on a
//! foreign-key violation. The one it repairs rather than refuses is a deleted
//! player's rating rows, which it leaves out.

use super::game_log_tests::{TempDatabase, insert_old_game, pool_at};
use super::*;

/// What `Some(error)` says of the migration's refusal, and the database left at
/// 0008 either way.
async fn refused(pool: &Pool<Sqlite>) -> String {
    let error = migrate(pool).await.expect_err("0009 is refused");
    assert_eq!(
        applied_schema_version(pool).await.unwrap(),
        Some(8),
        "the database is left at 0008"
    );
    error.to_string()
}

async fn count(pool: &Pool<Sqlite>, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Runs a statement a test wrote: the SQL is the test's own text, with no value
/// from outside, which is the audit `AssertSqlSafe` relies on.
async fn run(pool: &Pool<Sqlite>, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn insert_player(pool: &Pool<Sqlite>, id: &str, name: &str) {
    sqlx::query(
        "insert into players (id, display_name, display_name_folded, email, password_hash,
            created_at, updated_at, last_seen_at, email_verified_at, preferences_json,
            email_verification_code_hash, email_verification_sent_at)
         values (?1, ?2, ?3, ?4, ?5, 100, 200, 300, 400, '{\"a\":1}', ?6, 500)",
    )
    .bind(id)
    .bind(name)
    .bind(name.to_lowercase())
    .bind(format!("{id}@example.com"))
    .bind(format!("hash-of-{id}"))
    .bind(format!("code-of-{id}"))
    .execute(pool)
    .await
    .expect("a player is inserted");
}

/// A database at 0008 holding what a running server does: players, ratings of a
/// player and of two engines, rating history (also of a third engine that has
/// history and no rating row), sessions and a reset token, and two games each
/// with its seats, moves, chat, invitation and log.
async fn populated() -> (Pool<Sqlite>, TempDatabase) {
    let (pool, file) = pool_at(8).await;
    insert_player(&pool, "alice", "Alice").await;
    insert_player(&pool, "bob", "Bob").await;
    for game in ["g1", "g2"] {
        insert_old_game(&pool, game).await;
        run(
            &pool,
            &format!(
                "insert into game_participants (id, game_id, seat_number, kind, display_name,
                    player_id, engine_id, score, joined_at, outcome, bingo_count)
                 values ('{game}-seat-0', '{game}', 0, 'human', 'Alice', 'alice', null, 10, 1, 'win', 0),
                        ('{game}-seat-1', '{game}', 1, 'engine', 'Greedy', null, 'greedy-v1', 5, 1, 'loss', 1)"
            ),
        )
        .await;
        run(
            &pool,
            &format!(
                "insert into game_moves (id, game_id, move_number, seat_number, move_type,
                    payload_json, score_delta, created_at)
                 values ('{game}-move-1', '{game}', 1, 0, 'place', '{{}}', 10, 1)"
            ),
        )
        .await;
        run(
            &pool,
            &format!(
                "insert into game_messages (id, game_id, player_id, display_name, body, created_at)
                 values ('{game}-chat', '{game}', 'alice', 'Alice', 'hi', 1)"
            ),
        )
        .await;
        run(
            &pool,
            &format!(
                "insert into game_invitations (id, game_id, invited_player_id, inviting_player_id,
                    seat_number, status, created_at, responded_at, invited_email)
                 values ('{game}-inv', '{game}', 'bob', 'alice', 1, 'pending', 1, null, null)"
            ),
        )
        .await;
        run(
            &pool,
            &format!(
                "insert into game_events (game_id, seq, version, kind, actor_id, payload_json, created_at)
                 values ('{game}', 1, 1, 'created', 'alice', '{{}}', 1)"
            ),
        )
        .await;
    }
    run(
        &pool,
        "insert into sessions (id, player_id, token_hash, created_at, last_seen_at, expires_at, stay_logged_in)
         values ('s1', 'alice', 'th1', 11, 22, 33, 1), ('s2', 'bob', 'th2', 12, 23, null, 0)",
    )
    .await;
    run(
        &pool,
        "insert into password_reset_tokens (id, player_id, token_hash, created_at, expires_at)
         values ('t1', 'alice', 'reset', 1, 2)",
    )
    .await;
    run(
        &pool,
        "insert into player_ratings (subject_kind, subject_id, rating, games_rated, updated_at)
         values ('player', 'alice', 1520.5, 3, 50), ('player', 'bob', 1480, 2, 60),
                ('engine', 'greedy-v1', 1612.25, 7, 70),
                ('engine', 'second-v1', 1555, 4, 80)",
    )
    .await;
    run(
        &pool,
        "insert into rating_history (id, subject_kind, subject_id, game_id, rating_before, rating_after, created_at)
         values ('h1', 'player', 'alice', 'g1', 1500, 1510, 10),
                ('h2', 'player', 'alice', 'g2', 1510, 1520.5, 20),
                ('h3', 'engine', 'greedy-v1', 'g1', 1600, 1612.25, 10),
                ('h4', 'engine', 'second-v1', 'g2', 1540, 1555, 20),
                ('h5', 'engine', 'history-only-v1', 'g1', 1500, 1490, 10),
                ('h6', 'engine', 'history-only-v1', 'g2', 1490, 1495.5, 20)",
    )
    .await;
    (pool, file)
}

#[tokio::test]
async fn it_runs_on_an_empty_database() {
    let (pool, _file) = pool_at(8).await;
    migrate(&pool).await.expect("0009 applies");
    assert_eq!(applied_schema_version(&pool).await.unwrap(), Some(10));
    assert_eq!(count(&pool, "players").await, 0);
    let violations: i64 = sqlx::query_scalar("select count(*) from pragma_foreign_key_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(violations, 0);
}

#[tokio::test]
async fn the_tables_declare_the_foreign_keys_71_08_lists() {
    let (pool, _file) = pool_at(9).await;
    let mut declared: Vec<(String, String, String)> = Vec::new();
    for table in [
        "game_moves",
        "game_messages",
        "game_participants",
        "game_invitations",
        "game_events",
        "sessions",
        "password_reset_tokens",
        "player_ratings",
        "rating_history",
    ] {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select \"from\", \"table\", on_delete from pragma_foreign_key_list('{table}')"
        )))
        .fetch_all(&pool)
        .await
        .unwrap();
        for row in rows {
            declared.push((
                format!("{table}.{}", row.get::<String, _>(0)),
                row.get(1),
                row.get(2),
            ));
        }
    }
    let expected = [
        ("game_moves.game_id", "games", "CASCADE"),
        ("game_messages.game_id", "games", "CASCADE"),
        ("game_messages.player_id", "players", "SET NULL"),
        ("game_participants.game_id", "games", "CASCADE"),
        ("game_participants.player_id", "players", "SET NULL"),
        ("game_invitations.game_id", "games", "CASCADE"),
        ("game_invitations.invited_player_id", "players", "CASCADE"),
        ("game_invitations.inviting_player_id", "players", "CASCADE"),
        ("game_events.game_id", "games", "CASCADE"),
        ("sessions.player_id", "players", "CASCADE"),
        ("password_reset_tokens.player_id", "players", "CASCADE"),
        ("player_ratings.player_id", "players", "CASCADE"),
        ("rating_history.player_id", "players", "CASCADE"),
        ("rating_history.game_id", "games", "SET NULL"),
    ];
    for (from, table, action) in expected {
        assert!(
            declared.contains(&(from.to_string(), table.to_string(), action.to_string())),
            "{from} references {table} on delete {action}; declared: {declared:?}"
        );
    }
    assert_eq!(declared.len(), expected.len(), "no other key: {declared:?}");
    // Deleting a game nulls its points' `game_id`, which the index serves.
    let indexes: Vec<String> =
        sqlx::query_scalar("select name from pragma_index_list('rating_history')")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        indexes.contains(&"idx_rating_history_game_id".to_string()),
        "{indexes:?}"
    );
}

/// The cascades are the database's, so every connection the server opens has
/// foreign keys on: the pool is the one `persistence::connect` makes, not one
/// built here, and each of its connections is checked, with a cascade that only
/// works if they are on.
#[tokio::test]
async fn every_connection_of_the_servers_pool_enforces_foreign_keys() {
    let path = std::env::temp_dir().join(format!(
        "tile-lite-elite-pragma-{}.sqlite3",
        uuid::Uuid::new_v4()
    ));
    let pool = connect(&format!("sqlite://{}", path.display()))
        .await
        .expect("the server's pool opens");

    // Two connections held at once are two connections, not one reused.
    let mut first = pool.acquire().await.unwrap();
    let mut second = pool.acquire().await.unwrap();
    for connection in [&mut first, &mut second] {
        let on: i64 = sqlx::query_scalar("pragma foreign_keys")
            .fetch_one(&mut **connection)
            .await
            .unwrap();
        assert_eq!(on, 1, "a connection has foreign keys on");
    }
    drop((first, second));

    insert_player(&pool, "alice", "Alice").await;
    run(
        &pool,
        "insert into sessions (id, player_id, token_hash, created_at, last_seen_at)
         values ('s', 'alice', 'th', 1, 2)",
    )
    .await;
    sqlx::query(
        "insert into sessions (id, player_id, token_hash, created_at, last_seen_at)
                 values ('orphan', 'nobody', 'th', 1, 2)",
    )
    .execute(&pool)
    .await
    .expect_err("a session for no account is refused");
    run(&pool, "delete from players where id = 'alice'").await;
    assert_eq!(count(&pool, "sessions").await, 0, "the cascade ran");
    pool.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

#[tokio::test]
async fn a_populated_database_keeps_its_players_and_ratings_and_loses_its_games() {
    let (pool, _file) = populated().await;
    migrate(&pool).await.expect("0009 applies");
    assert_eq!(applied_schema_version(&pool).await.unwrap(), Some(10));

    // Games, and everything keyed to one, are gone; a reset token is not copied.
    for table in [
        "games",
        "game_participants",
        "game_moves",
        "game_messages",
        "game_invitations",
        "game_events",
        "password_reset_tokens",
    ] {
        assert_eq!(count(&pool, table).await, 0, "{table}");
    }

    // Players are kept, every column; an account is added for each engine that
    // had a rating or a history.
    type Player = (
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        i64,
        String,
    );
    let players: Vec<Player> = sqlx::query_as(
        "select id, display_name, display_name_folded, email, password_hash,
            email_verification_code_hash, email_verification_sent_at, email_verified_at,
            created_at, updated_at, last_seen_at, preferences_json
         from players where email is not null order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected_player = |id: &str, name: &str| -> Player {
        (
            id.to_string(),
            name.to_string(),
            name.to_lowercase(),
            format!("{id}@example.com"),
            format!("hash-of-{id}"),
            format!("code-of-{id}"),
            500,
            400,
            100,
            200,
            300,
            "{\"a\":1}".to_string(),
        )
    };
    assert_eq!(
        players,
        [
            expected_player("alice", "Alice"),
            expected_player("bob", "Bob")
        ]
    );
    let alice = get_player_by_id(&pool, "alice").await.unwrap().unwrap();
    assert_eq!(alice.last_seen_at, Some(300));
    assert_eq!(count(&pool, "players").await, 5);
    assert!(get_player_by_name(&pool, "ALICE").await.unwrap().is_some());

    // Sessions are kept, every column.
    type Session = (String, String, String, i64, i64, Option<i64>, bool);
    let sessions: Vec<Session> = sqlx::query_as(
        "select id, player_id, token_hash, created_at, last_seen_at, expires_at, stay_logged_in
         from sessions order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        sessions,
        [
            (
                "s1".to_string(),
                "alice".to_string(),
                "th1".to_string(),
                11,
                22,
                Some(33),
                true
            ),
            (
                "s2".to_string(),
                "bob".to_string(),
                "th2".to_string(),
                12,
                23,
                None,
                false
            )
        ]
    );

    // An engine's account has no address and no password, a random identifier
    // of its own (not the engine's id), and the rating rows moved to it; every
    // existing rating is the `official` edition's.
    let mut bots = Vec::new();
    for engine in ["greedy-v1", "second-v1", "history-only-v1"] {
        let bot = get_player_by_name(&pool, &format!("{} (BOT)", engine.to_uppercase()))
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{engine} has an account"));
        assert_eq!(bot.display_name, format!("{engine} (bot)"));
        assert!(bot.is_bot());
        assert_eq!((bot.email(), bot.password_hash()), (None, None));
        let id = uuid::Uuid::parse_str(&bot.id).expect("the identifier is a UUID");
        assert_eq!(id.get_version_num(), 4, "{engine}: random, as a person's");
        assert_ne!(bot.id, engine, "not the engine's id");
        bots.push(bot);
    }
    let ids: std::collections::BTreeSet<&str> = bots.iter().map(|bot| bot.id.as_str()).collect();
    assert_eq!(ids.len(), 3, "one account each");
    let (greedy, second, history_only) = (&bots[0], &bots[1], &bots[2]);

    let ratings: Vec<(String, String, f64, i64, i64)> = sqlx::query_as(
        "select player_id, edition, rating, games_rated, updated_at from player_ratings
         order by player_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut expected = vec![
        ("alice".to_string(), "official".to_string(), 1520.5, 3, 50),
        ("bob".to_string(), "official".to_string(), 1480.0, 2, 60),
        (greedy.id.clone(), "official".to_string(), 1612.25, 7, 70),
        (second.id.clone(), "official".to_string(), 1555.0, 4, 80),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        ratings, expected,
        "the history-only engine has an account and no rating row"
    );

    // Rating history is kept, with no game, and each engine's moved to its
    // account, the history-only engine's too.
    let history: Vec<(String, String, Option<String>, f64, f64)> = sqlx::query_as(
        "select id, player_id, game_id, rating_before, rating_after from rating_history order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        history,
        [
            ("h1".to_string(), "alice".to_string(), None, 1500.0, 1510.0),
            ("h2".to_string(), "alice".to_string(), None, 1510.0, 1520.5),
            ("h3".to_string(), greedy.id.clone(), None, 1600.0, 1612.25),
            ("h4".to_string(), second.id.clone(), None, 1540.0, 1555.0),
            (
                "h5".to_string(),
                history_only.id.clone(),
                None,
                1500.0,
                1490.0
            ),
            (
                "h6".to_string(),
                history_only.id.clone(),
                None,
                1490.0,
                1495.5
            ),
        ]
    );

    let violations: i64 = sqlx::query_scalar("select count(*) from pragma_foreign_key_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(violations, 0, "the foreign keys hold");
}

#[tokio::test]
async fn what_the_migration_leaves_alone_keeps_its_rows() {
    let (pool, _file) = populated().await;
    run(
        &pool,
        "insert into database_size_history (recorded_on, recorded_at, players, sessions, games,
            invitations, chat_messages, database_bytes, games_in_memory)
         values ('2026-12-01', 1, 2, 2, 2, 2, 2, 4096, 2)",
    )
    .await;
    let profiles = count(&pool, "engine_profiles").await;
    run(
        &pool,
        "insert into engine_profiles (id, name, version, capabilities_json, created_at, updated_at)
         values ('greedy-v1', 'Greedy', '1', '{}', 1, 1)",
    )
    .await;
    migrate(&pool).await.expect("0009 applies");
    assert_eq!(count(&pool, "database_size_history").await, 1);
    assert_eq!(count(&pool, "engine_profiles").await, profiles + 1);
    assert_eq!(count(&pool, "_sqlx_migrations").await, 10);
}

#[tokio::test]
async fn deleting_a_game_deletes_its_log_and_leaves_its_rating_points_with_no_game() {
    let (pool, _file) = pool_at(9).await;
    insert_player(&pool, "alice", "Alice").await;
    insert_old_game(&pool, "g").await;
    run(
        &pool,
        "insert into game_events (game_id, seq, version, kind, actor_id, payload_json, created_at)
         values ('g', 1, 1, 'created', 'alice', '{}', 1)",
    )
    .await;
    run(
        &pool,
        "insert into rating_history (id, player_id, edition, game_id, rating_before, rating_after, created_at)
         values ('h', 'alice', 'official', 'g', 1500, 1510, 1)",
    )
    .await;
    assert!(delete_game(&pool, "g").await.unwrap());
    assert_eq!(count(&pool, "game_events").await, 0);
    let game: Option<String> = sqlx::query_scalar("select game_id from rating_history")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(game, None, "the point outlives its game with none");
}

#[tokio::test]
async fn a_player_holding_a_bots_name_stops_the_migration_naming_the_account() {
    for name in [
        "greedy-v1 (bot)",
        "Greedy-V1 (BOT)",
        "Alice (Bot)",
        "ALICE (BOT)",
        "Alice (bot)   ",
    ] {
        let (pool, _file) = populated().await;
        insert_player(&pool, "clash", name).await;
        let message = refused(&pool).await;
        assert!(
            message.contains(name) && message.contains("clash"),
            "{name:?}: {message}"
        );
        // Nothing was changed: the players and the games are as they were.
        assert_eq!(count(&pool, "players").await, 3, "{name:?}");
        assert_eq!(count(&pool, "games").await, 2, "{name:?}");
    }
}

#[tokio::test]
async fn a_name_that_only_looks_like_a_bots_is_not_refused() {
    for name in ["Alice (bot) the great", "(bot)", "Robot (bots)", "bot"] {
        let (pool, _file) = populated().await;
        insert_player(&pool, "other", name).await;
        migrate(&pool)
            .await
            .unwrap_or_else(|e| panic!("{name:?}: {e}"));
    }
}

#[tokio::test]
async fn a_trigger_or_a_view_stops_the_migration_naming_it() {
    let (pool, _file) = populated().await;
    run(&pool, "create view the_players as select id from players").await;
    let message = refused(&pool).await;
    assert!(message.contains("the_players"), "{message}");

    let (pool, _file) = populated().await;
    run(
        &pool,
        "create trigger on_session after insert on sessions begin select 1; end",
    )
    .await;
    let message = refused(&pool).await;
    assert!(message.contains("on_session"), "{message}");
}

#[tokio::test]
async fn a_row_that_breaks_a_foreign_key_stops_the_migration() {
    // A session for an account that is gone: the copy is checked as it happens.
    let (pool, _file) = populated().await;
    run(
        &pool,
        "insert into sessions (id, player_id, token_hash, created_at, last_seen_at)
         values ('orphan', 'nobody', 'th', 1, 2)",
    )
    .await;
    refused(&pool).await;
    assert_eq!(count(&pool, "sessions").await, 3);
    assert_eq!(count(&pool, "games").await, 2);

    // A rating or a point of a kind nothing writes: only a deleted person's rows
    // are left out, so any other copied row with no account still stops it.
    for sql in [
        "insert into player_ratings (subject_kind, subject_id, rating, games_rated, updated_at)
         values ('team', 'nobody', 1500, 1, 1)",
        "insert into rating_history
            (id, subject_kind, subject_id, game_id, rating_before, rating_after, created_at)
         values ('stray', 'team', 'nobody', 'g1', 1500, 1510, 10)",
    ] {
        let (pool, _file) = populated().await;
        run(&pool, sql).await;
        refused(&pool).await;
    }
}

/// Before 0.4.11 deleting an account left its rating and its points behind
/// (DEL-7 says they go), and production holds some. The migration leaves out
/// those rows and no others.
#[tokio::test]
async fn a_deleted_players_ratings_and_points_are_left_out_and_no_others() {
    let (untouched, _file) = populated().await;
    let (ratings, points) = (
        count(&untouched, "player_ratings").await,
        count(&untouched, "rating_history").await,
    );

    let (pool, _file) = populated().await;
    run(
        &pool,
        "insert into player_ratings (subject_kind, subject_id, rating, games_rated, updated_at)
         values ('player', 'nobody', 1512, 1, 1), ('player', 'no-points', 1488, 1, 1)",
    )
    .await;
    run(
        &pool,
        "insert into rating_history
            (id, subject_kind, subject_id, game_id, rating_before, rating_after, created_at)
         values ('stray', 'player', 'nobody', 'g1', 1500, 1512, 10)",
    )
    .await;
    migrate(&pool).await.expect("0009 applies");

    assert_eq!(count(&pool, "player_ratings").await, ratings);
    assert_eq!(count(&pool, "rating_history").await, points);
    for table in ["player_ratings", "rating_history"] {
        let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select count(*) from {table} where player_id in ('nobody', 'no-points')"
        )))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(left, 0, "{table}");
    }
}

/// The last statements of the migration, which refuse a violation the copies
/// did not meet. The copies check each row as it is inserted, so this proves the
/// guard itself: the statements are the file's own, run where a violation stands.
#[tokio::test]
async fn the_guard_at_the_end_fails_on_any_violation_and_passes_on_none() {
    let file = include_str!("../../migrations/0009_foreign_keys_and_bot_accounts.sql");
    let start = file
        .find("create temp table fk_ok")
        .expect("the migration ends with its guard");
    let guard = &file[start..];

    let (pool, _file) = pool_at(9).await;
    sqlx::raw_sql(guard)
        .execute(&pool)
        .await
        .expect("no violation passes");

    let mut connection = pool.acquire().await.unwrap();
    sqlx::query("pragma foreign_keys = off")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query(
        "insert into sessions (id, player_id, token_hash, created_at, last_seen_at)
         values ('orphan', 'nobody', 'th', 1, 2)",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    let error = sqlx::raw_sql(guard)
        .execute(&mut *connection)
        .await
        .expect_err("a violation fails the guard");
    assert!(error.to_string().contains("CHECK"), "{error}");
}
