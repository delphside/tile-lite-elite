#!/usr/bin/env bash
# Take a consistent copy of the production database and put it somewhere the
# production machine cannot reach (#174), then report it through post-metric.sh
# (#224).
#
# **Why offsite at all.** `deploy.sh` already snapshots before every deploy and
# keeps five — a good procedure that protects against a bad deploy, and useless
# against losing the box, because the snapshots are on the box. Two gaps: nothing
# leaves the VM, and nothing happens without a deploy, so a quiet fortnight means
# the newest copy is a fortnight old.
#
# **Why the VM cannot destroy what it writes.** The credential is a bucket-scoped
# pre-authenticated request with *permit object writes* and listing off. Tested
# from this machine on 2026-08-21: PUT 200, and GET, LIST, DELETE and HEAD all
# 404. So an attacker here — or a bug in this script — cannot remove a backup.
# The one thing a write PAR *can* do is overwrite an existing name, which is why
# the bucket has object versioning on and why the name carries a timestamp.
#
# **Why `VACUUM INTO` rather than tar.** SQLite runs in WAL mode, so copying the
# database file while the server holds it can catch the main file without the WAL
# entry that completes it. `VACUUM INTO` writes a single consistent file with the
# server still running — no downtime, and nothing to reassemble on restore.
#
# Usage: backup-to-oci.sh          (run by tile-lite-elite-backup.timer)
set -euo pipefail

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<'EOF'
usage: backup-to-oci.sh

Takes a consistent VACUUM INTO copy of the environment's database and
sends it through upload.sh, beside this script. TLE_UPLOAD in the one
/var/lib/turpin/tile-lite-elite/*/.env chooses where it goes: `par`
(OCI Object Storage via a write-only pre-authenticated request, from
PAR_URL or ~/.tile-lite-elite-backup-par), `local` (uploads/ in that
state folder) or `local-fail` (tests). It holds that folder's `lock`
for the run, waiting up to TLE_LOCK_WAIT seconds (default 1800), and
finds the server by its Compose labels.

Refuses (exit 1) when:
  - there is not exactly one /var/lib/turpin/tile-lite-elite/*/.env
    (TLE_TURPIN_ROOT overrides the root)
  - TLE_UPLOAD is not par, local or local-fail
  - TLE_UPLOAD is par, no PAR_URL is set and
    ~/.tile-lite-elite-backup-par is unreadable
    -> "error: no PAR_URL, and no ~/.tile-lite-elite-backup-par"
  - there is not exactly one running server container
  - the fresh copy fails PRAGMA integrity_check
    -> "error: integrity check failed on the fresh copy: ..."
  - the upload itself fails (the previous backup is left untouched)
    -> "error: upload failed; the previous backup is untouched"

Exits 75 (a blip: try again later) when the lock is not free within the wait.

On success, records the time in ~/.tile-lite-elite-last-backup, which
the disk timer posts as JobAgeHours job=backup, and posts JobSucceeded.

Exits 3 (completed with errors) when the backup uploaded but its time
could not be recorded; JobSucceeded is still posted:
  -> "error: backup uploaded but its time was not recorded in <file>, ..."

Only warns (exit 0) when the backup uploaded and was recorded but
JobSucceeded did not post:
  -> "warning: backup uploaded but JobSucceeded did not post"
EOF
  exit 0
fi

HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=upload.sh
. "$HERE/upload.sh"

tle_upload_init || exit 1

# A deploy holds the same lock, so a backup never reads a database mid-change.
# Run again under it, waiting longer than a deploy takes.
if [[ -z "${TLE_LOCKED:-}" ]]; then
  # A wait that runs out exits 75, a blip (docs/1.10): the next run may find it free.
  exec env TLE_LOCKED=1 flock -w "${TLE_LOCK_WAIT:-1800}" -E 75 "$STATE_DIR/lock" bash "$0" "$@"
fi

STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# The server by its Compose labels. Not `turpin-host compose`, which refuses
# while the deploy lock is held, and this script holds it.
mapfile -t SERVERS < <(docker ps -q \
  --filter label=com.docker.compose.project=tile-lite-elite \
  --filter label=com.docker.compose.service=server \
  --filter status=running)
if [[ ${#SERVERS[@]} -ne 1 ]]; then
  echo "error: expected one running tile-lite-elite server container, found ${#SERVERS[@]}" >&2
  exit 1
fi
SERVER="${SERVERS[0]}"

# --- 1. a consistent copy, with the server still serving ---------------------
#
# Into /data so the file lands on the volume the container can write, then out
# through `docker cp`.
docker exec "$SERVER" \
  sqlite3 /data/tile-lite-elite.sqlite3 "VACUUM INTO '/data/backup-$STAMP.sqlite3'"
docker cp "$SERVER:/data/backup-$STAMP.sqlite3" "$WORK/db.sqlite3"
docker exec "$SERVER" rm -f "/data/backup-$STAMP.sqlite3"

# --- 2. verify it before trusting it ------------------------------------------
#
# A backup nobody has opened is a hypothesis. `integrity_check` on the copy costs
# a second at this size and turns "the file transferred" into "the file is a
# database", which are different claims.
RESULT="$(sqlite3 "$WORK/db.sqlite3" 'PRAGMA integrity_check;' 2>&1 || true)"
if [[ "$RESULT" != "ok" ]]; then
  echo "error: integrity check failed on the fresh copy: $RESULT" >&2
  exit 1
fi

gzip -9 "$WORK/db.sqlite3"
SIZE="$(stat -c%s "$WORK/db.sqlite3.gz")"

# --- 3. upload -----------------------------------------------------------------
#
if ! tle_upload "$WORK/db.sqlite3.gz" "db-$STAMP.sqlite3.gz" 300; then
  echo "error: upload failed; the previous backup is untouched" >&2
  exit 1
fi

echo "uploaded db-$STAMP.sqlite3.gz ($SIZE bytes)"

# --- 4. say that it worked ------------------------------------------------------
#
# The time of this success goes in ~/.tile-lite-elite-last-backup, and the disk
# timer posts its age as `JobAgeHours job=backup` (post-disk-metrics.sh). The
# alarm is that age over a threshold, so it watches for **absence of success**
# rather than for a failure message: this script crashing or the timer never
# being enabled leaves the age growing, and neither would ever send a failure. A
# host that is down posts no age at all, which *disk timer stopped* catches.
# Every earlier exit above is a failure and records nothing. `JobSucceeded` is
# the history of each run in Metrics Explorer; the alarms read the age.
LAST="$HOME/.tile-lite-elite-last-backup"
# Written beside and renamed, so the disk timer never reads half a number.
STATUS=0   # becomes 3: uploaded, but the time was not recorded
if ! { date -u +%s > "$LAST.new" && mv "$LAST.new" "$LAST"; }; then
  echo "error: backup uploaded but its time was not recorded in $LAST, so the alarm will fire; fix the file, then run sudo systemctl start tile-lite-elite-backup.service" >&2
  STATUS=3
fi
"$HERE/post-metric.sh" JobSucceeded 1 job=backup \
  || echo "warning: backup uploaded but JobSucceeded did not post" >&2
exit "$STATUS"
