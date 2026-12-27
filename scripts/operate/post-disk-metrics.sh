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
# instead of staying silent. A record that is not epoch seconds is treated the
# same way, with a warning. The job ages are in hours to one decimal; the
# drill's is in whole days.
#
# **A record later than now means the clock went back after it was written**,
# because each age reads its record first and the clock second: a job that
# succeeds during a run is never ahead of that run. A small correction (up to
# CLOCK_SLACK) is an ordinary clock adjustment just after a success, so the age
# is zero, and it can delay an alarm by no more than the slack. A larger one
# would hold the age at zero until the clock passed the record again, so it
# posts 9999 with a warning. A record older than the correction is not ahead,
# so nothing here can show that its age is low by that much.
#
# Every post is attempted whatever the others do, so one failing cannot hide
# another.
#
# Exit (docs/1.10): 0 all posted; 3 completed with errors: a post failed and the
#       others were still tried;
#       2 could not measure the disk.
set -euo pipefail

NO_RECORD=9999
CLOCK_SLACK=300   # seconds a record may be ahead of the clock and still count as now

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<EOF
usage: post-disk-metrics.sh
       MOUNT=/ DRILL_FILE=... post-disk-metrics.sh

Posts DiskFreePercent (dimension mount=<MOUNT>, default /),
JobAgeHours for job=backup and job=logcheck (hours since the time in
~/.tile-lite-elite-last-<job>), and RestoreDrillAgeDays (days since
the time in DRILL_FILE). An age posts $NO_RECORD where its file is missing,
holds no epoch seconds or holds a time more than $CLOCK_SLACK seconds
later than now, or the clock cannot be read.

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

# Free share from available and total bytes, to one decimal. `avail` is what an
# unprivileged process can use, which is what fills first.
FREE="$(df --output=avail,size -B1 "$MOUNT" 2>/dev/null \
  | awk 'NR == 2 && $2 > 0 { printf "%.1f", $1 * 100 / $2 }')" || FREE=""
[[ -n "$FREE" ]] || { echo "error: cannot read free space for $MOUNT" >&2; exit 2; }

# Seconds since the epoch time recorded in file $1, or nothing where there is no
# usable record. The clock is read after the record, never before: the posts take
# seconds each, and a job can record its success between them.
age_seconds() {
  local file="$1" recorded now age
  [[ -r "$file" ]] || return 0
  recorded="$(< "$file")"
  if [[ ! "$recorded" =~ ^[0-9]+$ ]]; then
    echo "warning: $file does not hold epoch seconds; posting $NO_RECORD" >&2
    return 0
  fi
  # Checked here: `set -e` does not stop a function called in "$(...)".
  now="$(date -u +%s)" || {
    echo "warning: cannot read the clock; posting $NO_RECORD for $file" >&2
    return 0
  }
  # 10#: a leading zero must not make bash read the number as octal.
  age=$(( now - 10#$recorded ))
  if (( age < -CLOCK_SLACK )); then
    echo "warning: $file holds a time $(( -age )) seconds later than now; posting $NO_RECORD" >&2
    return 0
  fi
  echo $(( age < 0 ? 0 : age ))
}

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
