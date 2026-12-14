#!/usr/bin/env bats

# e2e-clean.sh on the schema after migration 0009: it deletes the test players
# and the games they sat in, and the foreign keys' cascades remove the rest. The
# rating history of a deleted player goes with the player; that of a deleted game
# stays (RET-2), which the second case shows with a player who is kept.

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  CLEAN="$BATS_TEST_DIRNAME/../develop/e2e-clean.sh"
  MIGRATIONS="$BATS_TEST_DIRNAME/../../crates/server-game/migrations"
  export E2E_DB_FILE="$BATS_TEST_TMPDIR/test.sqlite3"
  export E2E_TARGET=local
  unset E2E_PREFIX PLAYWRIGHT_BASE_URL
  for f in "$MIGRATIONS"/*.sql; do sqlite3 "$E2E_DB_FILE" < "$f"; done
  sqlite3 "$E2E_DB_FILE" <<'SQL'
insert into players (id, display_name, display_name_folded, email, password_hash, created_at, updated_at)
  values ('p-test', 'T-e2e-run_a', 't-e2e-run_a', 'a@example.test', 'x', 1, 1),
         ('p-real', 'Real Player', 'real player', 'r@example.test', 'x', 1, 1);
insert into sessions (id, player_id, token_hash, created_at, last_seen_at, expires_at)
  values ('s1', 'p-test', 'h1', 1, 1, 9);
insert into password_reset_tokens (id, player_id, token_hash, created_at, expires_at)
  values ('t1', 'p-test', 'h', 1, 9);
insert into player_ratings (player_id, edition, rating, updated_at)
  values ('p-test', 'official', 1510, 1), ('p-real', 'official', 1490, 1);
insert into games (id, created_at, status, variant, language, board_layout, turn_number, current_seat, snapshot_json)
  values ('g1', 1, 'finished', 'official', 'en', 'std', 0, 0, '{}');
insert into game_participants (game_id, seat_id, seat_number, player_id, joined_at)
  values ('g1', 0, 0, 'p-test', 1), ('g1', 1, 1, 'p-real', 1);
insert into game_moves (id, game_id, move_number, seat_number, move_type, payload_json, created_at)
  values ('m1', 'g1', 1, 0, 'pass', '{}', 1);
insert into game_messages (id, game_id, player_id, body, created_at) values ('c1', 'g1', 'p-test', 'hi', 1);
insert into game_invitations (id, game_id, invited_player_id, inviting_player_id, seat_id, status, created_at)
  values ('i1', 'g1', 'p-real', 'p-test', 1, 'pending', 1);
insert into rating_history (id, player_id, edition, game_id, rating_before, rating_after, created_at)
  values ('h1', 'p-test', 'official', 'g1', 1500, 1510, 1),
         ('h2', 'p-real', 'official', 'g1', 1500, 1490, 1);
SQL
}

q() { sqlite3 "$E2E_DB_FILE" "$1"; }

@test "removes the test player, their game and what hangs on them, and breaks no foreign key" {
  run "$CLEAN"
  assert_success
  assert_output --partial "removed 1 test player(s)"
  assert_equal "$(q "select count(*) from players where id = 'p-test'")" 0
  assert_equal "$(q "select count(*) from sessions")" 0
  assert_equal "$(q "select count(*) from password_reset_tokens")" 0
  assert_equal "$(q "select count(*) from games")" 0
  assert_equal "$(q "select count(*) from game_participants")" 0
  assert_equal "$(q "select count(*) from game_moves")" 0
  assert_equal "$(q "select count(*) from game_messages")" 0
  assert_equal "$(q "select count(*) from game_invitations")" 0
  assert_equal "$(q "select count(*) from player_ratings where player_id = 'p-test'")" 0
  assert_equal "$(q "pragma foreign_key_check")" ""
}

@test "keeps another player's rating history, with no game" {
  run "$CLEAN"
  assert_success
  assert_equal "$(q "select count(*) from players where id = 'p-real'")" 1
  assert_equal "$(q "select count(*) from player_ratings where player_id = 'p-real'")" 1
  assert_equal "$(q "select count(*), count(game_id) from rating_history")" "1|0"
  assert_equal "$(q "select player_id from rating_history")" "p-real"
}

@test "refuses, removing nothing, on a database not yet at 0009" {
  old="$BATS_TEST_TMPDIR/old.sqlite3"
  for f in "$MIGRATIONS"/000[1-8]_*.sql; do sqlite3 "$old" < "$f"; done
  sqlite3 "$old" "insert into players (id, display_name, display_name_folded, email, password_hash, created_at, updated_at)
    values ('p-test', 'T-e2e-run_a', 't-e2e-run_a', 'a@example.test', 'x', 1, 1);"
  E2E_DB_FILE="$old" run "$CLEAN"
  assert_failure
  assert_output --partial "not at migration 0009"
  assert_equal "$(sqlite3 "$old" "select count(*) from players")" 1
}
