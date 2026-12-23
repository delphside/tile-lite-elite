#!/usr/bin/env bats

# check-log-hygiene-nightly.sh, with a stub journalctl and a stub post-metric.sh
# beside a copy of the script, and the real validator and schema. The recorded
# time and the metric are on the clean path only: a dirty run, which exits 1 and
# writes its exceptions, records and posts nothing, and the growing age is what
# the alarm watches for (#224 R1).

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  D="$BATS_TEST_TMPDIR"
  mkdir -p "$D/bin" "$D/ops"
  cp "$BATS_TEST_DIRNAME/../operate/check-log-hygiene-nightly.sh" \
     "$BATS_TEST_DIRNAME/../operate/check-log-hygiene.py" \
     "$BATS_TEST_DIRNAME/../../docs/4.4.7-log-events.md" "$D/ops/"
  printf '#!/usr/bin/env bash\necho "$*" >> "%s/posts"\nexit "${POST_EXIT:-0}"\n' "$D" > "$D/ops/post-metric.sh"
  printf '#!/usr/bin/env bash\ncat "%s/journal"\n' "$D" > "$D/bin/journalctl"
  printf '#!/usr/bin/env bash\necho "flock $*" >> "%s/locks"\n' "$D" > "$D/bin/flock"
  chmod +x "$D/ops/post-metric.sh" "$D/bin/journalctl" "$D/bin/flock"
  export EXCEPTIONS="$D/exceptions.log"
  export HOME="$D"
}

nightly() { run env PATH="$D/bin:$PATH" bash "$D/ops/check-log-hygiene-nightly.sh"; }

@test "a clean run posts JobSucceeded job=logcheck once and uploads no marker" {
  : > "$D/journal"
  nightly
  assert_success
  assert_equal "$(cat "$D/posts")" "JobSucceeded 1 job=logcheck"
  run grep -c "marker-" "$D/ops/check-log-hygiene-nightly.sh"
  assert_output 0
}

@test "a clean run records its time as epoch seconds, for the disk timer's age" {
  : > "$D/journal"
  BEFORE="$(date -u +%s)"
  nightly
  assert_success
  RECORDED="$(cat "$D/.tile-lite-elite-last-logcheck")"
  assert [ "$RECORDED" -ge "$BEFORE" ]
  assert [ "$RECORDED" -le "$(date -u +%s)" ]
}

@test "a clean run whose time cannot be recorded exits 3, names the rerun, and still posts" {
  : > "$D/journal"
  mkdir "$D/.tile-lite-elite-last-logcheck.new"
  nightly
  assert_equal "$status" 3
  assert_output --partial "not recorded"
  assert_output --partial "systemctl start tile-lite-elite-log-check.service"
  assert_equal "$(cat "$D/posts")" "JobSucceeded 1 job=logcheck"
}

@test "a record and a post that both fail still exit 3, not the post's status" {
  : > "$D/journal"
  mkdir "$D/.tile-lite-elite-last-logcheck.new"
  POST_EXIT=2 nightly
  assert_equal "$status" 3
}

@test "a clean run whose post fails still records the time" {
  : > "$D/journal"
  POST_EXIT=75 nightly
  assert [ -s "$D/.tile-lite-elite-last-logcheck" ]
}

@test "a dirty run fails, writes its exceptions, and records and posts nothing" {
  echo '{"timestamp":"2026-08-21T19:11:15Z","level":"INFO","message":"x","target":"t","email":"a@b.com"}' > "$D/journal"
  nightly
  assert_equal "$status" 1
  assert [ ! -e "$D/posts" ]
  assert [ ! -e "$D/.tile-lite-elite-last-logcheck" ]
  run grep -c EXCEPTIONS "$EXCEPTIONS"
  assert_output 1
}

@test "a clean run whose post fails exits with the post's own status" {
  : > "$D/journal"
  POST_EXIT=75 nightly
  assert_equal "$status" 75
}

@test "it takes no lock: it only reads the journal" {
  : > "$D/journal"
  nightly
  assert_success
  assert [ ! -e "$D/locks" ]
}
