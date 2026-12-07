# Migrations

This folder holds the versioned schema migrations, which sqlx's `Migrator`
(`persistence::migrate`) runs at server startup, and which a deploy also
runs as a step of its own
([4.3.7 §8.1](../../../docs/4.3.7-how-testing-and-release-work.md#81-the-hooks)).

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
