#!/usr/bin/env bats

# merge-to-release.sh (#344 R4, R5). gh, ci-status.sh and the board are stubbed,
# because the whole point of the script is which questions it asks and what it
# does with the answers. The merge itself is GitHub's and is not under test;
# that it is not reached when a check fails is the thing that matters.

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  SCRIPT="$BATS_TEST_DIRNAME/../deliver/merge-to-release.sh"
  export STUB_DIR="$BATS_TEST_TMPDIR"
  BIN="$STUB_DIR/bin"; mkdir -p "$BIN"
  # One stub for every gh call, dispatching on the subcommand. MERGED records the
  # whole merge call: the strategy was unasserted until 2026-09-09, and
  # `--rebase` rewrites the commits, so the tested SHA is not the landed SHA and
  # the commit stamp breaks after the merge, where nothing can see it.
  cat > "$BIN/gh" <<'STUB'
#!/usr/bin/env bash
case "$1 $2" in
  "pr view")  cat "$STUB_DIR/pr.json" ;;
  "pr merge") printf '%s\n' "$*" > "$STUB_DIR/MERGED" ;;
  "api "*)    cat "$STUB_DIR/baseref" ;;
  "run list") cat "$STUB_DIR/runs" ;;
  *)          echo "unexpected gh: $*" >&2; exit 9 ;;
esac
STUB
  # Exits 0 unless the spec it is given is named in CI_FAIL, and records what it
  # was asked, so the second question, the one a blunt implementation forgets,
  # is seen to be asked at all.
  cat > "$BIN/ci-status.sh" <<'STUB'
#!/usr/bin/env bash
spec=""
while (( $# )); do [[ "$1" == "--run" ]] && { shift; spec="$1"; }; shift; done
echo "$spec" >> "$STUB_DIR/ASKED"
for bad in ${CI_FAIL:-}; do [[ "$spec" == "$bad" ]] && exit 1; done
exit 0
STUB
  # The tip's CI verdict (delphside/programme#348): records what it was asked,
  # and answers as TIP says: green (default), red or missing.
  cat > "$BIN/board-release.py" <<'STUB'
#!/usr/bin/env bash
echo "verdict $*" >> "$STUB_DIR/ASKED"
echo "${TURPIN_GH_REPO:-unset}" > "$STUB_DIR/VERDICT_REPO"
case "${TIP:-green}" in
  green)   echo '{"passed":true,"checks":{"check":"success","e2e":"success"},"failures":[]}'; exit 0 ;;
  red)     echo '{"passed":false,"checks":{"check":"success","e2e":"failure"},"failures":["check e2e is failure"]}'; exit 1 ;;
  missing) echo '{"passed":false,"checks":{"check":"missing","e2e":"missing"},"failures":["x"]}'; exit 1 ;;
  redmissing) echo '{"passed":false,"checks":{"check":"failure","e2e":"missing"},"failures":["x"]}'; exit 1 ;;
  refused) echo '{"refused":"GitHub could not be read"}'; exit 1 ;;
  broken)  echo 'profile: no key' >&2; exit 70 ;;
esac
STUB
  cat > "$BIN/board-profile.py" <<'STUB'
#!/usr/bin/env bash
[[ "$*" == "get release.required_checks" ]] || { echo "unexpected board-profile: $*" >&2; exit 9; }
printf 'check\ne2e\n'
STUB
  # The board correction: asserted to be triggered, not what it does. SYNC_FAIL
  # makes it fail, which is the case that must not fail the merge.
  cat > "$BIN/board-pr-state.py" <<'STUB'
#!/usr/bin/env bash
echo "ran" > "$STUB_DIR/SYNCED"
[ -n "${SYNC_FAIL:-}" ] && exit 1
exit 0
STUB
  chmod +x "$BIN"/*
  export PATH="$BIN:$PATH" CI_STATUS="$BIN/ci-status.sh" SYNC_PR_STATE="$BIN/board-pr-state.py" \
    BOARD_RELEASE="$BIN/board-release.py" BOARD_PROFILE="$BIN/board-profile.py"
  : > "$STUB_DIR/ASKED"
  pr '"baseRefName":"release/0.7.3","state":"OPEN","isDraft":false'
  printf 'bbbbbbbbbbbb\n' > "$STUB_DIR/baseref"
  printf 'pull_request\t301-x\npush\trelease/0.7.3\n' > "$STUB_DIR/runs"
}

pr() { printf '{"number":9,"headRefName":"301-x","headRefOid":"aaaaaaaaaaaa",%s}' "$1" > "$STUB_DIR/pr.json"; }
merge() { run "$SCRIPT" "$@"; }
merged() { [ -f "$STUB_DIR/MERGED" ]; }

@test "a green pull request onto a green tip merges, having asked about both" {
  merge 9
  assert_success
  assert merged
  run grep -qx pull_request "$STUB_DIR/ASKED"
  assert_success
  run grep -qx "verdict checks bbbbbbbbbbbb --require check e2e" "$STUB_DIR/ASKED"
  assert_success
  # The verdict is read from the repository gh is asked about.
  run cat "$STUB_DIR/VERDICT_REPO"
  assert_output "delphside/tile-lite-elite"
}

@test "a red pull request is refused, and nothing is merged" {
  export CI_FAIL=pull_request
  merge 9
  assert_equal "$status" 1
  refute merged
}

# The case a blunt implementation misses.
@test "a green pull request onto a red tip is refused, and nothing is merged" {
  export TIP=red
  merge 9
  assert_equal "$status" 1
  refute merged
}

# R5: absence is never a silent pass.
@test "a missing pull-request run refuses, out loud, and nothing is merged" {
  printf 'push\trelease/0.7.3\n' > "$STUB_DIR/runs"
  merge 9
  assert_equal "$status" 1
  assert_output --regexp 'No .* run for'
  refute merged
}

@test "a missing run for the tip refuses, and nothing is merged" {
  export TIP=missing
  merge 9
  assert_equal "$status" 1
  assert_output --partial "No result for the tip"
  refute merged
}

@test "--allow-missing-run passes a tip with no result, never a red one" {
  TIP=missing merge 9 --allow-missing-run
  assert_success
  TIP=red merge 9 --allow-missing-run
  assert_equal "$status" 1
}

@test "--allow-missing-run does not pass a tip with a red check beside a missing one" {
  TIP=redmissing merge 9 --allow-missing-run
  assert_equal "$status" 1
  refute merged
}

@test "a verdict the board cannot read refuses, with or without --allow-missing-run" {
  for tip in refused broken; do
    TIP=$tip merge 9 --allow-missing-run
    assert_equal "$status" 1
    refute merged
  done
}

@test "--allow-missing-run proceeds, and still says the run was absent" {
  printf 'push\trelease/0.7.3\n' > "$STUB_DIR/runs"
  merge 9 --allow-missing-run
  assert_success
  assert_output --regexp 'No .* run for'
}

# Refused for that reason, before CI is asked: without a run for main the
# script would refuse later anyway, which let a missing check pass until
# 2026-09-27.
@test "a pull request onto main is refused as not a release branch, before CI is asked" {
  pr '"baseRefName":"main","state":"OPEN","isDraft":false'
  merge 9
  assert_equal "$status" 1
  assert_output --partial "which is not a release branch"
  assert_equal "$(grep -c . "$STUB_DIR/ASKED")" 0
  refute merged
}

@test "a draft is refused" {
  pr '"baseRefName":"release/0.7.3","state":"OPEN","isDraft":true'
  merge 9
  assert_equal "$status" 1
}

@test "an already-merged pull request is refused" {
  pr '"baseRefName":"release/0.7.3","state":"MERGED","isDraft":false'
  merge 9
  assert_equal "$status" 1
}

@test "--check-only passes the checks, and merges and corrects nothing" {
  merge 9 --check-only
  assert_success
  refute merged
  assert [ ! -f "$STUB_DIR/SYNCED" ]
  # Either order.
  merge --check-only 9
  refute merged
  assert [ ! -f "$STUB_DIR/SYNCED" ]
}

@test "a non-numeric argument is a usage error" {
  merge notanumber
  assert_equal "$status" 2
}

# #338 was tested as 21d40b2 and landed as fa25f7a with a different tree, so
# its run proved a commit that never existed on the release branch, and the
# rewritten commit then failed check-commit-stamp.sh. A merge preserves each
# commit's tree, so stamps survive.
@test "the merge is a merge, never a rebase, and the branch is still deleted" {
  merge 9
  run cat "$STUB_DIR/MERGED"
  assert_output --partial -- --merge
  refute_output --partial -- --rebase
  assert_output --partial -- --delete-branch
}

# PR State goes stale between a merge and the next verify.sh; #401 sat in
# Approved long enough on 2026-09-22 for the owner to notice first.
@test "a merge corrects the board" {
  merge 9
  assert [ -f "$STUB_DIR/SYNCED" ]
}

# The merge cannot be undone by a board field, so a failure here prints and the
# script still reports success.
@test "a failed correction still reports the merge, and says how to rerun it" {
  export SYNC_FAIL=1
  merge 9
  assert_success
  assert_output --partial 'run programme/scripts/board/board-pr-state.py'
}
