//! Migration 0010 (71-08, *Database*; the design authority, 2026-12-14): the
//! additive columns and tables 0009 does not build, `games.last_activity_at`
//! among them. A database migrated to the end has them with the declared keys,
//! and one migrated from a populated 0009 keeps every row.

use super::game_log_tests::{insert_old_game, pool_at};
use super::*;

/// One row of `pragma_foreign_key_list`: the table it points at and what a
/// delete of the parent does.
async fn foreign_keys(pool: &Pool<Sqlite>, table: &str) -> Vec<(String, String, String, String)> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select \"table\", \"from\", \"to\", on_delete from pragma_foreign_key_list('{table}')
         order by \"from\""
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

/// `(name, type, notnull, default, pk)` of a table's columns, in order.
async fn columns(
    pool: &Pool<Sqlite>,
    table: &str,
) -> Vec<(String, String, i64, Option<String>, i64)> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "select name, type, \"notnull\", dflt_value, pk from pragma_table_info('{table}')"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

fn column(
    name: &str,
    kind: &str,
    not_null: bool,
    default: Option<&str>,
    pk: i64,
) -> (String, String, i64, Option<String>, i64) {
    (
        name.to_string(),
        kind.to_string(),
        i64::from(not_null),
        default.map(str::to_string),
        pk,
    )
}

#[tokio::test]
async fn a_database_migrated_to_the_end_has_the_columns_tables_and_keys_71_08_declares() {
    let (pool, _file) = pool_at(10).await;
    assert_eq!(applied_schema_version(&pool).await.unwrap(), Some(10));

    let games = columns(&pool, "games").await;
    assert!(
        games.contains(&column("last_activity_at", "INTEGER", true, Some("0"), 0)),
        "{games:?}"
    );
    let players = columns(&pool, "players").await;
    assert!(
        players.contains(&column("stats_private", "INTEGER", true, Some("0"), 0)),
        "{players:?}"
    );

    assert_eq!(
        columns(&pool, "push_subscriptions").await,
        [
            column("id", "TEXT", false, None, 1),
            column("player_id", "TEXT", true, None, 0),
            column("endpoint", "TEXT", true, None, 0),
            column("p256dh", "TEXT", true, None, 0),
            column("auth", "TEXT", true, None, 0),
            column("created_at", "INTEGER", true, None, 0),
        ]
    );
    assert_eq!(
        columns(&pool, "notification_preferences").await,
        [
            column("player_id", "TEXT", true, None, 1),
            column("event_kind", "TEXT", true, None, 2),
            column("enabled", "INTEGER", true, None, 0),
        ]
    );
    for table in ["push_subscriptions", "notification_preferences"] {
        assert_eq!(
            foreign_keys(&pool, table).await,
            [(
                "players".to_string(),
                "player_id".to_string(),
                "id".to_string(),
                "CASCADE".to_string()
            )],
            "{table}"
        );
    }

    // One subscription for each endpoint.
    let unique: Vec<String> = sqlx::query_scalar(
        "select il.name from pragma_index_list('push_subscriptions') il
         join pragma_index_info(il.name) ii where il.\"unique\" = 1 and ii.name = 'endpoint'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(unique.len(), 1, "endpoint is unique");

    // The index on the invited address serves open rows with no addressee only.
    let (table, sql): (String, String) = sqlx::query_as(
        "select tbl_name, sql from sqlite_schema where name = 'idx_game_invitations_invited_email'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(table, "game_invitations");
    assert!(
        sql.contains("(invited_email)")
            && sql.contains("invited_player_id is null")
            && sql.contains("status = 'pending'"),
        "{sql}"
    );

    // And the cascades work: deleting a player deletes what is theirs.
    sqlx::query(
        "insert into players (id, display_name, display_name_folded, created_at, updated_at)
         values ('p', 'P', 'p', 1, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("insert into push_subscriptions values ('s', 'p', 'e', 'k', 'a', 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into notification_preferences values ('p', 'turn', 1)")
        .execute(&pool)
        .await
        .unwrap();
    // A subscription for a player who does not exist is refused.
    assert!(
        sqlx::query("insert into push_subscriptions values ('t', 'nobody', 'e2', 'k', 'a', 1)")
            .execute(&pool)
            .await
            .is_err()
    );
    sqlx::query("delete from players where id = 'p'")
        .execute(&pool)
        .await
        .unwrap();
    for table in ["push_subscriptions", "notification_preferences"] {
        let left: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {table}")))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(left, 0, "{table}");
    }
}

/// Every row of `table` as one string, over the columns it has now.
async fn dump(pool: &Pool<Sqlite>, table: &str, only: Option<&[String]>) -> String {
    let names: Vec<String> = columns(pool, table)
        .await
        .into_iter()
        .map(|column| column.0)
        .filter(|name| only.is_none_or(|only| only.contains(name)))
        .collect();
    let row = names
        .iter()
        .map(|name| format!("quote({name})"))
        .collect::<Vec<_>>()
        .join(" || ',' || ");
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select coalesce(group_concat(row, char(10)), '') from
         (select {row} as row from {table} order by 1)"
    )))
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_populated_0009_database_keeps_every_row_and_backfills_the_last_activity() {
    let (pool, _file) = pool_at(9).await;
    for (id, name) in [("alice", "Alice"), ("bob", "Bob")] {
        sqlx::query(
            "insert into players (id, display_name, display_name_folded, email, password_hash,
                created_at, updated_at, preferences_json)
             values (?1, ?2, ?3, ?4, 'hash', 100, 200, '{}')",
        )
        .bind(id)
        .bind(name)
        .bind(name.to_lowercase())
        .bind(format!("{id}@example.com"))
        .execute(&pool)
        .await
        .unwrap();
    }
    for (game, created) in [("g1", 1_000), ("g2", 2_000)] {
        insert_old_game(&pool, game).await;
        sqlx::query("update games set created_at = ?2 where id = ?1")
            .bind(game)
            .bind(created)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into game_participants (game_id, seat_id, seat_number, player_id, joined_at)
             values (?1, 7, 0, 'alice', 1)",
        )
        .bind(game)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into game_invitations (id, game_id, invited_player_id, inviting_player_id,
                seat_id, status, created_at, invited_email)
             values (?1, ?2, null, 'alice', 8, 'pending', 1, 'carol@example.com')",
        )
        .bind(format!("{game}-inv"))
        .bind(game)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into game_events (game_id, seq, version, kind, actor_id, payload_json, created_at)
             values (?1, 1, 1, 'created', 'alice', '{}', 1)",
        )
        .bind(game)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "insert into player_ratings (player_id, edition, rating, games_rated, updated_at)
         values ('alice', 'official', 1600, 3, 5)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let tables: Vec<String> = sqlx::query_scalar(
        "select name from sqlite_schema where type = 'table' and name not like 'sqlite_%'
         order by name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut before = Vec::new();
    let mut kept_columns = Vec::new();
    for table in &tables {
        let names: Vec<String> = columns(&pool, table)
            .await
            .into_iter()
            .map(|column| column.0)
            .collect();
        before.push(dump(&pool, table, None).await);
        kept_columns.push(names);
    }

    migrate(&pool).await.expect("0010 applies");
    assert_eq!(applied_schema_version(&pool).await.unwrap(), Some(10));

    for ((table, names), before) in tables.iter().zip(&kept_columns).zip(&before) {
        if table == "_sqlx_migrations" {
            continue;
        }
        assert_eq!(
            &dump(&pool, table, Some(names)).await,
            before,
            "{table} keeps every row and column it had"
        );
    }
    let rows: Vec<(String, i64, i64)> =
        sqlx::query_as("select id, created_at, last_activity_at from games order by id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            ("g1".to_string(), 1_000, 1_000),
            ("g2".to_string(), 2_000, 2_000)
        ],
        "an existing game's last activity is its creation"
    );
    let private: Vec<i64> = sqlx::query_scalar("select stats_private from players")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(private, [0, 0]);
    // Nothing is left unchecked by the foreign keys.
    let violations: i64 = sqlx::query_scalar("select count(*) from pragma_foreign_key_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(violations, 0);
}
