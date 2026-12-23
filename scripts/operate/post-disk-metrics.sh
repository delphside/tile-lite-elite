#!/usr/bin/env bash
# Post the host's disk figure and the age of each slow job's last success (#608,
# #224 R1 and R2).
#
# Run every 15 minutes by tile-lite-elite-disk.timer, on a timer of its own so
# that the nightly units dying does not silence the disk alarm. The reverse does
# not hold: every alarm on these four reads this timer's posts, so its own
# absence alarm, *disk timer stopped*, is what watches it.
# Four posts, all through post-metric.sh:
#
#   DiskFreePercent mount=/    the free share of the filesystem, 0 to 100
#   JobAgeHours job=backup     hours since backup-to-oci.sh last succeeded
#   JobAgeHours job=logcheck   hours since check-log-hygiene-nightly.sh was clean
#   RestoreDrillAgeDays        whole days since record-restore-drill.sh ran
#
# **Every job slower than this timer is alarmed on an age, not an absence.** The
# job records the time of its success on the host, this timer posts how old that
# record is, and the alarm is a threshold on the age. OCI's absence alarms do not
# work for a daily job: an interval longer than 24 hours is not valid, and
# `[24h]` with `absent(3d)` returned no data on production (#608's R1 rows).
#
# With no record, as on a rebuilt host, an age posts 9999, so its alarm fires
# instead of staying silent. A record that is not epoch seconds, or is later than
# now, is treated the same way, with a warning: a clock that has gone back must
# not hold an age at zero. The job ages are in hours to one decimal; the drill's
# is in whole days.
#
# Every post is attempted whatever the others do, so one failing cannot hide
# another.
#
# Exit (docs/1.10): 0 all posted; 3 completed with errors: a post failed and the
#       others were still tried;
#       2 could not measure the disk.
set -euo pipefail

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<'EOF'
usage: post-disk-metrics.sh
       MOUNT=/ DRILL_FILE=... post-disk-metrics.sh

Posts DiskFreePercent (dimension mount=<MOUNT>, default /),
JobAgeHours for job=backup and job=logcheck (hours since the time in
~/.tile-lite-elite-last-<job>), and RestoreDrillAgeDays (days since
the time in DRILL_FILE). An age posts 9999 where its file is missing,
holds no epoch seconds or holds a time later than now.

Exits:
  0  all posted
  3  completed with errors: a post failed; the others were still attempted
  2  could not measure the disk
     -> "error: cannot read free space for <mount>"
EOF
  exit 0
fi

HERE="$(cd "$(dirname "$0")" && pwd)"
MOUNT="${MOUNT:-/}"
DRILL_FILE="${DRILL_FILE:-$HOME/.tile-lite-elite-restore-drill}"
NO_RECORD=9999

# Free share from available and total bytes, to one decimal. `avail` is what an
# unprivileged process can use, which is what fills first.
FREE="$(df --output=avail,size -B1 "$MOUNT" 2>/dev/null \
  | awk 'NR == 2 && $2 > 0 { printf "%.1f", $1 * 100 / $2 }')" || FREE=""
[[ -n "$FREE" ]] || { echo "error: cannot read free space for $MOUNT" >&2; exit 2; }

# Seconds since the epoch time recorded in file $1, or nothing where there is no
# usable record.
age_seconds() {
  local file="$1" recorded
  [[ -r "$file" ]] || return 0
  recorded="$(< "$file")"
  if [[ ! "$recorded" =~ ^[0-9]+$ ]]; then
    echo "warning: $file does not hold epoch seconds; posting $NO_RECORD" >&2
    return 0
  fi
  # 10#: a leading zero must not make bash read the number as octal.
  local age=$(( NOW - 10#$recorded ))
  if (( age < 0 )); then
    echo "warning: $file holds a time later than now; posting $NO_RECORD" >&2
    return 0
  fi
  echo "$age"
}

NOW="$(date -u +%s)"
STATUS=0   # becomes 3: carried on past a failed post
"$HERE/post-metric.sh" DiskFreePercent "$FREE" "mount=$MOUNT" || STATUS=3

for JOB in backup logcheck; do
  SECONDS_OLD="$(age_seconds "$HOME/.tile-lite-elite-last-$JOB")"
  if [[ -n "$SECONDS_OLD" ]]; then
    HOURS="$(awk -v s="$SECONDS_OLD" 'BEGIN { printf "%.1f", s / 3600 }')"
  else
    HOURS="$NO_RECORD"
  fi
  "$HERE/post-metric.sh" JobAgeHours "$HOURS" "job=$JOB" || STATUS=3
done

SECONDS_OLD="$(age_seconds "$DRILL_FILE")"
DAYS="${SECONDS_OLD:+$(( SECONDS_OLD / 86400 ))}"
"$HERE/post-metric.sh" RestoreDrillAgeDays "${DAYS:-$NO_RECORD}" || STATUS=3
exit "$STATUS"
