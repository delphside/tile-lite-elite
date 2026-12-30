# Migrations

This folder holds the versioned schema migrations, which sqlx's `Migrator`
(`persistence::migrate`) runs at server startup, and which a deploy also
runs as a step of its own
([4.3.7 §7.1](../../../docs/4.3.7-how-testing-and-release-work.md#71-the-hooks)).

Each schema change is one numbered file, from `0001_baseline.sql` on, applied
in number order. The tables they create are in
[4.4.2](../../../docs/4.4.2-database-schema.md#actual-current-shape).

## Rules

1. **Never edit a migration file once it has been applied anywhere**, a local
   database included. sqlx checksums each applied migration, and a changed file
   makes the next start fail with `MigrateError::VersionMismatch`
   ([4.4.2](../../../docs/4.4.2-database-schema.md#notes)).
2. **To change the schema, add a file** named `NNNN_description.sql`, `NNNN`
   being the next four-digit number and `description` in lower-case snake case.
   - Write ordinary schema statements: `alter table ... add column ...`, or a
     plain `create table ...` for a new table.
   - Leave out `if not exists`, which only `0001_baseline.sql` uses: a
     migration applies once and fails loudly when it cannot.
3. **Keep a change additive**, in the columns and in the shape of
   `snapshot_json`, as the `#[serde(default)]` fields of `PersistedGame` and
   `PersistedVariantRules` in `persistence.rs` are. A change that cannot be
   additive follows rule 4 or, where
   [4.2.4](../../../docs/4.2.4-persistence.md#games-may-be-discarded-for-a-breaking-schema-change)
   allows, discards games.
4. **Drop or rename a column in two releases.** To drop one:
   1. ship code that stops reading and writing it (a `not null` column needs a
      default first);
   2. drop it in a migration in a later release.

   To rename one:
   1. ship a migration that adds the new column and backfills it from the old
      one, with code that reads the new column and writes both;
   2. in a later release, stop writing the old column and drop it in a
      migration.

## Migrations that are not additive

- **`0009_foreign_keys_and_bot_accounts.sql`** is not additive, and drops
  columns without the two releases of rule 4, as 3.0 is unreleased and 71-08
  allows (the design authority's answers 1 and 2). It runs in sqlx's one
  transaction: it renames each table it changes to `*_old` before it creates
  any new one, drops the old indexes first (an index keeps its name through a
  rename), creates the tables with their foreign keys, copies what is kept and
  drops the `*_old` tables. It renames `game_invitations.seat_number` to
  `seat_id` (the column holds a seat's id, which it never was a number of),
  changes `game_participants`' key (`id` dropped, `seat_id` added, the key now
  (`game_id`, `seat_id`)), drops `game_participants.kind`, `.display_name` and
  `.engine_id` and `game_messages.display_name`, and adds `idx_rating_history_game_id`, so
  deleting a game does not scan `rating_history`: it is in 0009 itself, as 0009
  is not deployed anywhere yet. It **deletes every game** and what is keyed to one,
  makes an account (no address, no password) for each engine that has ratings or rating history,
  and keys ratings by account and edition. It leaves out the ratings and history
  of a player whose account is gone. It stops, leaving the database at
  0008, naming the account, for a player already holding a bot's name
  (`<engine> (bot)`), for a trigger or a view, or for a foreign key that a copy
  breaks. `0008_game_events.sql` is not edited: 0009 rebuilds the table it made.

## Migrations that are additive

- **`0010_activity_and_the_rest_of_the_storage_columns.sql`** adds
  `games.last_activity_at` (backfilled with `created_at`; the game's save writes
  it for RET-3's activity), `players.stats_private`, the tables
  `push_subscriptions` and `notification_preferences` with their foreign keys,
  and `idx_game_invitations_invited_email`. Only `last_activity_at` has a
  reader or writer in the code: the rest have none yet, and are 71-08's *Database*
  table, built now because every schema change the project needs ships in 1.0.0
  (D64).

Rolling back across any migration, additive or not, restores the database from
the snapshot taken before it
([4.3.6](../../../docs/4.3.6-when-a-release-goes-wrong.md#2-roll-back-across-a-migration)).

## Build and tests

- `build.rs` reruns the build when anything in `migrations/` changes, so the
  next `cargo build` or `cargo run` embeds a new file.
- Each test that needs a database migrates a file of its own
  ([4.3.7 §2.1](../../../docs/4.3.7-how-testing-and-release-work.md#21-how-the-tests-are-shaped))
  (server-game's `test_database_url`), because sqlx's cross-connection migration
  lock is a no-op for SQLite.
