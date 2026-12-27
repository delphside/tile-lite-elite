#!/usr/bin/env bats

# post-disk-metrics.sh and record-restore-drill.sh, with the clock, df and
# post-metric.sh stubbed. post-metric.sh is a stub beside a copy of the script,
# which finds it by its own directory, recording each call.
#
# The restore-drill alarm fires above 100 days, so the boundary is the case that
# matters: 100 days must post 100 and 101 must post 101. And a host with no
# recorded drill must post a figure far above it, because an alarm that waits for
# a datapoint never fires on a host that never had one (#224). The backup and log
# check ages follow the same model in hours, to one decimal, so a threshold of
# 26 hours is passed at 26.1 and not at 26.0.

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  D="$BATS_TEST_TMPDIR"
  mkdir -p "$D/bin" "$D/ops"
  cp "$BATS_TEST_DIRNAME/../operate/post-disk-metrics.sh" \
     "$BATS_TEST_DIRNAME/../operate/record-restore-drill.sh" "$D/ops/"
  # Records every call, and fails the metric named in POST_FAIL. DURING_FIRST
  # is run once, during the first post: what a job does while this run posts.
  cat > "$D/ops/post-metric.sh" <<STUB
#!/usr/bin/env bash
echo "\$*" >> "$D/posts"
if [[ -n "\${DURING_FIRST:-}" && "\$1" == DiskFreePercent ]]; then eval "\$DURING_FIRST"; fi
[[ "\${POST_FAIL:-}" != "\$1" ]]
STUB
  chmod +x "$D/ops/post-metric.sh"
  # 70 of 100 bytes available: 70.0% free.
  cat > "$D/bin/df" <<'STUB'
#!/usr/bin/env bash
echo "$*" >> "${DF_ARGS_FILE:-/dev/null}"
[[ -z "${DF_FAIL:-}" ]] || exit 1
printf '    Avail  1B-blocks\n%s\n' "${DF_LINE:-70 100}"
STUB
  # Only the epoch reading is stubbed; anything else is the real date. The file
  # `clock`, where a test writes one, is the time from then on.
  cat > "$D/bin/date" <<'STUB'
#!/usr/bin/env bash
if [[ "$*" == "-u +%s" ]]; then cat "$HOME/clock" 2>/dev/null || echo "$NOW"; else exec /usr/bin/env -i /bin/date "$@"; fi
STUB
  chmod +x "$D/bin/df" "$D/bin/date"
  export NOW=1800000000
  export DRILL_FILE="$D/drill"
  export HOME="$D"
}

disk() { run env PATH="$D/bin:$PATH" bash "$D/ops/post-disk-metrics.sh" "$@"; }
record() { run env PATH="$D/bin:$PATH" bash "$D/ops/record-restore-drill.sh" "$@"; }

drill_days_ago() { echo $(( NOW - $1 * 86400 - ${2:-0} )) > "$DRILL_FILE"; }
# job_seconds_ago <job> <seconds>
job_seconds_ago() { echo $(( NOW - $2 )) > "$D/.tile-lite-elite-last-$1"; }
job_age() { grep "^JobAgeHours .* job=$1\$" "$D/posts"; }

@test "DiskFreePercent is posted with the mount dimension" {
  disk
  assert_success
  assert_equal "$(grep '^DiskFreePercent' "$D/posts")" "DiskFreePercent 70.0 mount=/"
}

@test "the mount is the one asked for, in both the measurement and the dimension" {
  export DF_ARGS_FILE="$D/df-args"
  MOUNT=/data disk
  assert_success
  assert_equal "$(grep '^DiskFreePercent' "$D/posts")" "DiskFreePercent 70.0 mount=/data"
  run grep -c -- '/data' "$D/df-args"
  assert_output 1
}

@test "free space is the available share of the total, to a decimal" {
  DF_LINE="333 1000" disk
  assert_equal "$(grep '^DiskFreePercent' "$D/posts")" "DiskFreePercent 33.3 mount=/"
}

@test "a drill 100 days ago posts 100" {
  drill_days_ago 100
  disk
  assert_success
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 100"
}

@test "a drill 101 days ago posts 101" {
  drill_days_ago 101
  disk
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 101"
}

@test "whole days: a second short of 101 days is still 100" {
  drill_days_ago 101 -1
  disk
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 100"
}

@test "a drill today posts 0" {
  drill_days_ago 0
  disk
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 0"
}

# The existence case: a rebuilt host has never had a drill.
@test "no recorded drill posts 9999, so the threshold alarm fires" {
  assert [ ! -e "$DRILL_FILE" ]
  disk
  assert_success
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 9999"
}

@test "an unreadable record posts 9999 with a warning, not a silent zero" {
  echo "yesterday" > "$DRILL_FILE"
  disk
  assert_success
  assert_output --partial "warning"
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 9999"
}

@test "a backup exactly 26 hours ago posts 26.0, and 6 minutes later 26.1" {
  job_seconds_ago backup $(( 26 * 3600 ))
  disk
  assert_success
  assert_equal "$(job_age backup)" "JobAgeHours 26.0 job=backup"
  : > "$D/posts"
  job_seconds_ago backup $(( 26 * 3600 + 360 ))
  disk
  assert_equal "$(job_age backup)" "JobAgeHours 26.1 job=backup"
}

@test "a log check 36 hours and 6 minutes ago posts 36.1" {
  job_seconds_ago logcheck $(( 36 * 3600 + 360 ))
  disk
  assert_equal "$(job_age logcheck)" "JobAgeHours 36.1 job=logcheck"
}

@test "each job's age reads its own record" {
  job_seconds_ago backup 3600
  job_seconds_ago logcheck 7200
  disk
  assert_equal "$(job_age backup)" "JobAgeHours 1.0 job=backup"
  assert_equal "$(job_age logcheck)" "JobAgeHours 2.0 job=logcheck"
}

@test "a job that just succeeded posts 0.0" {
  job_seconds_ago backup 0
  disk
  assert_equal "$(job_age backup)" "JobAgeHours 0.0 job=backup"
}

# A job may finish while this run is posting. Rehearsal, 2026-12-27: a backup
# recorded 2 seconds into a run posted 9999, which would have raised the alarm
# for an hour after a good backup.
# during_run <seconds into the run>: both jobs and the drill succeed then
during_run() {
  export DURING_FIRST="echo $(( NOW + $1 )) | tee $D/clock $D/.tile-lite-elite-last-backup $D/.tile-lite-elite-last-logcheck > $DRILL_FILE"
}

@test "a success recorded during the run posts an age of zero, with no warning" {
  job_seconds_ago backup $(( 24 * 3600 ))
  during_run 2
  disk
  assert_success
  refute_output --partial "warning"
  assert_equal "$(job_age backup)" "JobAgeHours 0.0 job=backup"
  assert_equal "$(job_age logcheck)" "JobAgeHours 0.0 job=logcheck"
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 0"
}

# Longer than the slack, so a clock read at the script's start fails it.
@test "a success recorded during a run that a slow post holds up is not later than now" {
  during_run 900
  disk
  assert_success
  refute_output --partial "warning"
  assert_equal "$(job_age backup)" "JobAgeHours 0.0 job=backup"
  assert_equal "$(job_age logcheck)" "JobAgeHours 0.0 job=logcheck"
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 0"
}

# The order itself: the record changes as soon as the clock is read, so a clock
# read before the record sees one later than now.
@test "each age reads its record before the clock" {
  job_seconds_ago backup 3600
  cat > "$D/bin/date" <<STUB
#!/usr/bin/env bash
echo $NOW
echo $(( NOW + 900 )) > "$D/.tile-lite-elite-last-backup"
STUB
  disk
  assert_success
  refute_output --partial "later than now"
  assert_equal "$(job_age backup)" "JobAgeHours 1.0 job=backup"
}

@test "a clock that cannot be read posts 9999 and says so" {
  job_seconds_ago backup 3600
  printf '#!/usr/bin/env bash\nexit 1\n' > "$D/bin/date"
  disk
  assert_success
  assert_output --partial "cannot read the clock"
  assert_equal "$(job_age backup)" "JobAgeHours 9999 job=backup"
}

@test "a clock put back by 5 minutes after a success posts an age of zero, with no warning" {
  job_seconds_ago backup -300
  drill_days_ago 0 -300
  disk
  assert_success
  refute_output --partial "later than now"
  assert_equal "$(job_age backup)" "JobAgeHours 0.0 job=backup"
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 0"
}

@test "a clock put back by more than 5 minutes posts 9999 with a warning, not an age held at zero" {
  job_seconds_ago backup -301
  drill_days_ago 0 -301
  disk
  assert_success
  assert_output --partial "last-backup holds a time 301 seconds later than now"
  assert_equal "$(job_age backup)" "JobAgeHours 9999 job=backup"
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 9999"
}

@test "a record with a leading zero is read as decimal, and every age still posts" {
  printf '0%s\n' $(( NOW - 3600 )) > "$D/.tile-lite-elite-last-backup"
  disk
  assert_success
  assert_equal "$(job_age backup)" "JobAgeHours 1.0 job=backup"
  run grep -c '^RestoreDrillAgeDays' "$D/posts"
  assert_output 1
}

# The existence case for the jobs: a rebuilt host, or one where a job never ran.
@test "no recorded job posts 9999 for each, so its threshold alarm fires" {
  disk
  assert_success
  assert_equal "$(job_age backup)" "JobAgeHours 9999 job=backup"
  assert_equal "$(job_age logcheck)" "JobAgeHours 9999 job=logcheck"
}

@test "an unreadable job record posts 9999 with a warning" {
  echo "last night" > "$D/.tile-lite-elite-last-logcheck"
  disk
  assert_success
  assert_output --partial "warning"
  assert_equal "$(job_age logcheck)" "JobAgeHours 9999 job=logcheck"
}

@test "every run posts all four, in one call each" {
  disk
  assert_success
  run wc -l < "$D/posts"
  assert_output 4
}

@test "a failed disk post still posts every age, and the run exits 3, completed with errors" {
  POST_FAIL=DiskFreePercent disk
  assert_equal "$status" 3
  run grep -c '^RestoreDrillAgeDays' "$D/posts"
  assert_output 1
  run grep -c '^JobAgeHours' "$D/posts"
  assert_output 2
}

@test "a failed age post still posts the rest, and the run exits 3" {
  POST_FAIL=JobAgeHours disk
  assert_equal "$status" 3
  run grep -c '^RestoreDrillAgeDays' "$D/posts"
  assert_output 1
}

@test "a disk that cannot be measured posts nothing and exits 2" {
  DF_FAIL=1 disk
  assert_equal "$status" 2
  assert_output --partial "cannot read free space"
  assert [ ! -e "$D/posts" ]
}

@test "record-restore-drill.sh records the time as epoch seconds, and the disk job reads it back" {
  record
  assert_success
  assert_equal "$(cat "$DRILL_FILE")" "$NOW"
  NOW=$(( NOW + 3 * 86400 )) disk
  assert_equal "$(grep '^RestoreDrillAgeDays' "$D/posts")" "RestoreDrillAgeDays 3"
}

@test "recording again replaces the time" {
  drill_days_ago 90
  record
  assert_equal "$(cat "$DRILL_FILE")" "$NOW"
}

@test "the record goes in the home directory by default" {
  unset DRILL_FILE
  record
  assert_success
  assert_equal "$(cat "$D/.tile-lite-elite-restore-drill")" "$NOW"
}

@test "a record that cannot be written is an error" {
  DRILL_FILE="$D/no-such-dir/drill" record
  assert_equal "$status" 2
  assert_output --partial "cannot record the drill"
}
