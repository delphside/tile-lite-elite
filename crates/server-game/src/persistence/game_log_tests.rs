//! The game log's table (migration 0008, 71-08 *Database*): it is added to a
//! database that already holds games, keeps them, takes a row once for each
//! version that moved, and goes with its game.

use super::*;
use sqlx::sqlite::SqlitePoolOptions;
use std::borrow::Cow;

async fn pool_at(version: i64) -> Pool<Sqlite> {
    let path = std::env::temp_dir().join(format!(
        "tile-lite-elite-migration-{}.sqlite3",
        uuid::Uuid::new_v4()
    ));
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("a database is opened");
    // The migrations a database had before 0008, as an older server ran them.
    let mut older = sqlx::migrate!("./migrations");
    older.migrations = Cow::Owned(
        older
            .migrations
            .iter()
            .filter(|migration| migration.version <= version)
            .cloned()
            .collect(),
    );
    older.run(&pool).await.expect("the older migrations run");
    pool
}

async fn insert_old_game(pool: &Pool<Sqlite>, id: &str) {
    sqlx::query(
        "insert into games (id, created_at, status, variant, language, board_layout,
            turn_number, current_seat, random_seed, snapshot_json)
         values (?1, 1, 'waiting', 'official', 'sowpods', 'official', 0, 0, 7, '{}')",
    )
    .bind(id)
    .execute(pool)
    .await
    .expect("an old game is inserted");
}

async fn event(pool: &Pool<Sqlite>, game: &str, seq: i64, version: i64, kind: &str) -> bool {
    sqlx::query(
        "insert into game_events (game_id, seq, version, kind, actor_id, payload_json, created_at)
         values (?1, ?2, ?3, ?4, null, '{}', 1)",
    )
    .bind(game)
    .bind(seq)
    .bind(version)
    .bind(kind)
    .execute(pool)
    .await
    .is_ok()
}

#[tokio::test]
async fn the_migration_adds_the_log_to_a_database_that_holds_games_and_keeps_them() {
    let pool = pool_at(7).await;
    insert_old_game(&pool, "old-1").await;
    insert_old_game(&pool, "old-2").await;
    let before: Option<String> =
        sqlx::query_scalar("select name from sqlite_schema where name = 'game_events'")
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert_eq!(before, None, "the old database has no log");

    migrate(&pool).await.expect("0008 applies");

    let games: i64 = sqlx::query_scalar("select count(*) from games")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(games, 2, "the games are kept");
    assert_eq!(applied_schema_version(&pool).await.unwrap(), Some(8));
    let rows: i64 = sqlx::query_scalar("select count(*) from game_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "an old game has no log yet");
    assert!(event(&pool, "old-1", 1, 1, "created").await);

    // A foreign key is not declared: the rebuild would rewrite it.
    let references: i64 =
        sqlx::query_scalar("select count(*) from pragma_foreign_key_list('game_events')")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(references, 0);
}

#[tokio::test]
async fn a_version_is_logged_once_and_a_hide_and_a_reminder_log_beside_it() {
    let pool = pool_at(8).await;
    assert!(event(&pool, "g", 1, 1, "created").await);
    assert!(event(&pool, "g", 2, 2, "passed").await);
    assert!(
        !event(&pool, "g", 3, 2, "chat_posted").await,
        "the database refuses an event written twice at one version"
    );
    assert!(
        !event(&pool, "g", 2, 3, "passed").await,
        "and a `seq` taken"
    );
    assert!(event(&pool, "g", 3, 2, "seat_hidden").await);
    assert!(event(&pool, "g", 4, 2, "reminder_sent").await);
    assert!(event(&pool, "g", 5, 3, "passed").await);
    assert!(
        event(&pool, "other", 1, 1, "created").await,
        "another game's versions are its own"
    );
}

#[tokio::test]
async fn delete_game_deletes_its_log_rows_and_no_other_games() {
    let pool = pool_at(8).await;
    insert_old_game(&pool, "a").await;
    insert_old_game(&pool, "b").await;
    for game in ["a", "b"] {
        assert!(event(&pool, game, 1, 1, "created").await);
        assert!(event(&pool, game, 2, 2, "started").await);
    }

    assert!(delete_game(&pool, "a").await.unwrap());

    let left: Vec<String> = sqlx::query_scalar("select distinct game_id from game_events")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(left, ["b"]);
}
