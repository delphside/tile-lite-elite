#!/usr/bin/env bash
set -euo pipefail

# e2e-clean.sh — remove Playwright E2E test data from the local dev database.
#
# Deletes every player whose display_name starts with the test prefix
# (default "T-e2e-"), plus the games they took part in; the foreign keys'
# cascades remove the rows that depend on them. Safe to run any time — it only
# ever touches prefixed test data. Runs automatically as the Playwright global teardown; also runnable by
# hand (`./scripts/develop/e2e-clean.sh`) or via `npm run clean` from e2e/.
#
# Note: this edits the DB directly. Any of these games still cached in a
# running server's memory are harmless leftovers — they clear on the next
# server restart and won't be re-saved unless touched.

REPO_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
# The suite's own prefix by default — every run's accounts. The global teardown
# overrides it with `T-e2e-<run>-`, so a run cleans only what it made (#252 R1);
# by hand, wanting all of them is the normal case.
PREFIX="${E2E_PREFIX:-T-e2e-}"
DB="${E2E_DB_FILE:-$REPO_DIR/data/tile-lite-elite.sqlite3}"

# **Clean where the tests ran, or refuse.** This defaulted to dev's file and
# `PLAYWRIGHT_BASE_URL` never reached it, so a run against preview created
# accounts in preview's volume, cleaned dev, and reported "removed 0 test
# player(s)" — which reads exactly like success (#128).
#
# The local path below is kept because it is fast and needs no server. Anything
# else goes through `clean-test-accounts.sh`, which knows how to reach each
# environment and refuses the ones it cannot.
TARGET="${E2E_TARGET:-${PLAYWRIGHT_BASE_URL:-local}}"
case "$TARGET" in
  local|dev|*localhost:8080*|*localhost:3000*|*127.0.0.1:8080*|*127.0.0.1:3000*)
    : # the sqlite file below is the right target
    ;;
  *)
    exec "$REPO_DIR/scripts/deliver/clean-test-accounts.sh" --prefix "$PREFIX" --target "$TARGET"
    ;;
esac

if ! command -v sqlite3 >/dev/null 2>&1; then
    echo "e2e-clean: sqlite3 not found on PATH; skipping" >&2
    exit 0
fi
if [[ ! -f "$DB" ]]; then
    echo "e2e-clean: no database at $DB (nothing to do)"
    exit 0
fi

# **Refuse a database that is not at 0009 yet.** The cascades below are 0009's: on
# an older schema the `delete from games` leaves the rows keyed to it and the
# `delete from players` leaves sessions and ratings, and the line below would
# still say it removed them. `sessions` has a foreign key only from 0009 on.
if [[ "$(sqlite3 "$DB" "select count(*) from pragma_foreign_key_list('sessions');")" == 0 ]]; then
    echo "e2e-clean: ${DB#"$REPO_DIR"/} is not at migration 0009 (sessions has no foreign key), so its cascades are not there; start the server on it to migrate it first. Nothing was removed." >&2
    exit 1
fi

# Escape any single quotes in the prefix for safe inlining into the LIKE.
esc_prefix=${PREFIX//\'/\'\'}

n=$(sqlite3 "$DB" "select count(*) from players where display_name like '${esc_prefix}%';")

# `foreign_keys` is off by default on a connection, and the pragma is a no-op
# inside a transaction, so it comes first. With it on, deleting a game removes
# its moves, messages, seats, invitations and log by cascade and keeps the rating
# history, with no game (RET-2); deleting a player removes their sessions, reset
# tokens, ratings and history.
sqlite3 "$DB" <<SQL
pragma foreign_keys = on;
begin;
create temp table _p as select id from players where display_name like '${esc_prefix}%';
create temp table _g as select distinct game_id from game_participants where player_id in (select id from _p);
delete from games   where id in (select game_id from _g);
delete from players where id in (select id from _p);
commit;
SQL

echo "e2e-clean: removed ${n} test player(s) matching '${PREFIX}%' and their games from ${DB#"$REPO_DIR"/}"
