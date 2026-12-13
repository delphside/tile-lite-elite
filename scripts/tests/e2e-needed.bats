#!/usr/bin/env bats

# e2e-needed.sh (delphside/programme#348, D4 and D5): whether a push's e2e job
# runs the suite. The shipping rule is the board's and runs for real against
# real commits; the previous tip's CI verdict is stubbed, as it is GitHub's.

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  load fixtures
  use_fake_profiles
  SCRIPT="$BATS_TEST_DIRNAME/../deliver/e2e-needed.sh"
  export REPO_DIR="$BATS_TEST_TMPDIR/repo"
  git init -q "$REPO_DIR"
  git -C "$REPO_DIR" config user.email t@t
  git -C "$REPO_DIR" config user.name t
  mkdir -p "$REPO_DIR/docs" "$REPO_DIR/crates/ui/src"
  echo one > "$REPO_DIR/docs/a.md"
  git -C "$REPO_DIR" add -A
  git -C "$REPO_DIR" commit -q -m base
  BASE_SHA="$(git -C "$REPO_DIR" rev-parse HEAD)"
  BIN="$BATS_TEST_TMPDIR/bin"; mkdir -p "$BIN"
  # The previous tip's verdict: passes unless VERDICT says otherwise, and
  # records that it was asked, and about which commit.
  cat > "$BIN/board-release.py" <<'STUB'
#!/usr/bin/env bash
echo "$*" >> "$BATS_TEST_TMPDIR/ASKED"
case "${VERDICT:-pass}" in
  pass) exit 0 ;;
  fail) exit 1 ;;
  *)    exit 70 ;;
esac
STUB
  cat > "$BIN/board-profile.py" <<'STUB'
#!/usr/bin/env bash
[[ -n "${NO_CHECKS:-}" ]] && exit 70
printf 'check\ne2e\n'
STUB
  chmod +x "$BIN"/*
  export BOARD_RELEASE="$BIN/board-release.py" BOARD_PROFILE="$BIN/board-profile.py"
}

commit_file() {   # <path> <message>
  echo "$RANDOM" > "$REPO_DIR/$1"
  git -C "$REPO_DIR" add -A
  git -C "$REPO_DIR" commit -q -m "$2"
}

@test "a push that brings a shipping commit runs the suite, without asking about the previous tip" {
  commit_file crates/ui/src/x.rs "the image changes"
  commit_file docs/b.md "docs on top"
  run "$SCRIPT" "$BASE_SHA" "$(git -C "$REPO_DIR" rev-parse HEAD)"
  assert_success
  assert [ ! -f "$BATS_TEST_TMPDIR/ASKED" ]
}

@test "a push that ships nothing over a passed verdict does not run the suite" {
  commit_file docs/b.md "docs only"
  run "$SCRIPT" "$BASE_SHA" "$(git -C "$REPO_DIR" rev-parse HEAD)"
  assert_equal "$status" 10
  run cat "$BATS_TEST_TMPDIR/ASKED"
  assert_output "checks $BASE_SHA --require check e2e"
}

# A documents commit on top of a red e2e must not turn the tip green.
@test "a push that ships nothing over a verdict not passed runs the suite" {
  commit_file docs/b.md "docs only"
  VERDICT=fail run "$SCRIPT" "$BASE_SHA" "$(git -C "$REPO_DIR" rev-parse HEAD)"
  assert_success
  VERDICT=broken run "$SCRIPT" "$BASE_SHA" "$(git -C "$REPO_DIR" rev-parse HEAD)"
  assert_success
}

@test "required checks that cannot be read run the suite" {
  commit_file docs/b.md "docs only"
  NO_CHECKS=1 run "$SCRIPT" "$BASE_SHA" "$(git -C "$REPO_DIR" rev-parse HEAD)"
  assert_success
}

@test "a new branch, with no previous tip, runs the suite" {
  commit_file docs/b.md "docs only"
  run "$SCRIPT" 0000000000000000000000000000000000000000 "$(git -C "$REPO_DIR" rev-parse HEAD)"
  assert_success
}

@test "an unreadable shipping profile is an error, neither answer" {
  commit_file docs/b.md "docs only"
  printf 'application = "widget"\n' > "$BATS_TEST_TMPDIR/bare.toml"
  PROGRAMME_PROFILE="$BATS_TEST_TMPDIR/bare.toml" run "$SCRIPT" "$BASE_SHA" "$(git -C "$REPO_DIR" rev-parse HEAD)"
  assert_equal "$status" 70
}

@test "a usage error is 2" {
  run "$SCRIPT" only-one
  assert_equal "$status" 2
}
