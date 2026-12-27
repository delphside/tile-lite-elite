#!/usr/bin/env bash
# The nightly log check on the production host (#174).
#
# Reads the day's journal, validates it against the schema `docs/4.4.7` declares,
# writes exceptions to its own log, and **only on a clean run** records the time
# in ~/.tile-lite-elite-last-logcheck and posts a `JobSucceeded` metric.
#
# **It creates nothing and touches nothing.** Owner, 2026-08-21: *"the production
# check should just check the production logs, and write its own exception log."*
# The rare events a week of production would not show are covered elsewhere — the
# regression suite drives them in CI, which is where driving belongs.
#
# **The recorded time is why this alerts at all.** The disk timer posts its age
# as `JobAgeHours job=logcheck` (post-disk-metrics.sh), and the alarm on that age
# fires for a dirty run *and* for this script crashing, the timer never being
# enabled, or the host being down. An alarm waiting for a failure message only
# ever catches the failure somebody thought of. `JobSucceeded` is the history of
# each clean run in Metrics Explorer; no alarm reads it.
#
# Usage: check-log-hygiene-nightly.sh      (run by tile-lite-elite-log-check.timer)
#
# Exit (docs/1.10): 0 the run was clean, recorded and the metric posted;
#       1 the validator reported exceptions, or failed (the report is appended to
#         the exceptions file and printed; nothing is recorded or posted, which
#         is what makes the alarm fire);
#       3 completed with errors: a clean run whose time could not be recorded
#         (the post is still tried, and its own failure does not hide this);
#       otherwise a clean run, recorded, whose post failed exits with
#       post-metric.sh's own status (1, 2, 64 or 75).
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
SINCE="${SINCE:-yesterday}"
EXCEPTIONS="${EXCEPTIONS:-$HOME/log-hygiene-exceptions.log}"
LAST="$HOME/.tile-lite-elite-last-logcheck"

STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT="$(mktemp)"; trap 'rm -f "$OUT"' EXIT

# `-o cat` gives the message as written — our JSON line and nothing of
# journald's own framing around it.
if journalctl CONTAINER_TAG=tle-server -o cat --since "$SINCE" \
   | python3 "$HERE/check-log-hygiene.py" --source production - > "$OUT" 2>&1; then
  printf '%s clean\n' "$STAMP" >> "$EXCEPTIONS"
  # Written beside and renamed, so the disk timer never reads half a number. A
  # failure to record makes the alarm fire as the age grows; it fails the run
  # too, so it shows in the unit's status.
  if ! { date -u +%s > "$LAST.new" && mv "$LAST.new" "$LAST"; }; then
    echo "error: clean run, but its time was not recorded in $LAST, so the alarm will fire; fix the file, then run sudo systemctl start tile-lite-elite-log-check.service" >&2
    "$HERE/post-metric.sh" JobSucceeded 1 job=logcheck || true
    exit 3
  fi
  # A failed post fails the run, so it shows in the unit's status.
  "$HERE/post-metric.sh" JobSucceeded 1 job=logcheck
  exit 0
fi

# A dirty run appends the whole report and records no time, so the age grows
# and the alarm fires. The exceptions accumulate here rather than being
# mailed: a channel that fires rarely and is read never is not a control, and
# `status.sh` surfaces a non-empty file where somebody is already looking.
{
  printf '%s EXCEPTIONS\n' "$STAMP"
  sed 's/^/    /' "$OUT"
  printf '\n'
} >> "$EXCEPTIONS"

cat "$OUT" >&2
exit 1
