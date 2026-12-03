#!/usr/bin/env bats

# check-release-version.sh. It runs during a release, and the cases that matter
# are the ones where it must not fail: a release should never be blocked because
# a tag is missing or GitHub is unreachable.
#
# Isolation is a PATH of symlinks to exactly the tools the script uses, and
# nothing else. An earlier version set `PATH=/usr/bin:/bin` and passed here while
# failing in CI, because gh lives in ~/.local/bin on this machine and in
# /usr/bin on a GitHub runner. Naming the tools is the only way to be sure of
# what is absent.

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  CHECK="$BATS_TEST_DIRNAME/../deliver/check-release-version.sh"
  D="$BATS_TEST_TMPDIR"
  BIN="$D/bin"; mkdir -p "$BIN"
  # Everything the script reaches for, including what its shebang and heredoc
  # need. A missing one shows up as exit 127, not as a wrong answer.
  local tool
  for tool in env bash cat git sed sort tail jq; do
    ln -s "$(command -v "$tool")" "$BIN/$tool"
  done
  PATH="$BIN" git init -q "$D/repo"
}

# No gh at all, so the only inputs are the arguments.
isolated() { run bash -c 'cd "$1" && PATH="$2" "${@:3}"' _ "$D/repo" "$BIN" "$CHECK" "$@"; }

# With a gh stub, so the API path is driven. Every case above it runs with no gh,
# which meant the query deciding whether a milestone carries functional change
# had never been exercised: rewritten from REST to GraphQL on 2026-08-26, and
# the suite stayed green because it could not see the path.
#
# The stub runs the real --jq filter. Returning pre-filtered output would
# exercise the branching and not the query, and a filter selecting nothing looks
# exactly like a milestone with nothing functional in it: `any(. == "a", "b")`
# is jq's one-argument form with a truthy generator, and matched everything.
with_gh() {   # <answer> <version> <previous>
  printf '%s' "$1" > "$D/answer.json"
  cat > "$BIN/gh" <<'STUB'
#!/usr/bin/env bash
filter=""; prev=""
for a in "$@"; do [[ "$prev" == "--jq" ]] && filter="$a"; prev="$a"; done
case "$*" in
  *"repo view"*) printf '%s\n' "delphside/tile-lite-elite" ;;
  *graphql*)
    # The query is recorded, so a case can assert what was asked and not only
    # how the answer was parsed.
    printf '%s\n' "$*" >> "$QUERY_LOG"
    if [[ -n "$filter" ]]; then jq -r "$filter" < "$ANSWER_FILE"; else cat "$ANSWER_FILE"; fi ;;
  *) : ;;
esac
STUB
  chmod +x "$BIN/gh"
  export ANSWER_FILE="$D/answer.json" QUERY_LOG="$D/queries"
  isolated "${@:2}"
}

FUNCTIONAL='{"data":{"search":{"nodes":[{"number":123,"title":"a change a user could notice",
  "issueFieldValues":{"nodes":[{"value":"functional","field":{"name":"Type of change"}}]}}]}}}'
EMPTY='{"data":{"search":{"nodes":[]}}}'
TOOLING='{"data":{"search":{"nodes":[{"number":124,"title":"a script change",
  "issueFieldValues":{"nodes":[{"value":"tooling","field":{"name":"Type of change"}}]}}]}}}'

PARENT='{"data":{"search":{"nodes":[{"number":125,"title":"a parent project",
  "subIssues":{"totalCount":3},
  "issueFieldValues":{"nodes":[{"value":"functional","field":{"name":"Type of change"}}]}}]}}}'
CHILD='{"data":{"search":{"nodes":[{"number":126,"title":"a work package",
  "subIssues":{"totalCount":0},
  "issueFieldValues":{"nodes":[{"value":"functional","field":{"name":"Type of change"}}]}}]}}}'

# Each of these is a release that must go ahead.
@test "no previous release passes, and says why" {
  isolated 0.4.26
  assert_success
  assert_output --partial "no previous release"
}

@test "an unparseable previous release passes, and says why" {
  isolated 0.4.26 not-a-version
  assert_success
  assert_output --partial "not an X.Y.Z version"
}

@test "no gh available passes, and says why" {
  isolated 0.4.26 0.4.25
  assert_success
  assert_output --partial "gh not available"
}

# A minor release is allowed to contain fixes, so it short-circuits before it
# would ever look at the milestone, which is why it passes with no gh.
@test "a minor or major release passes, without needing gh" {
  isolated 0.5.0 0.4.25
  assert_success
  assert_output --partial "minor or major release"
  isolated 1.0.0 0.4.25
  assert_success
}

# Bad arguments are the caller's fault, not a skip.
@test "no version, a non-version and a two-part version are usage errors" {
  run "$CHECK"
  assert_equal "$status" 2
  run "$CHECK" banana
  assert_equal "$status" 2
  run "$CHECK" 0.4
  assert_equal "$status" 2
}

# The whole point of the check, and the one behaviour no test drove until
# 2026-08-26.
@test "a patch carrying functional change is refused, and names the issue" {
  with_gh "$FUNCTIONAL" 0.4.26 0.4.25
  assert_equal "$status" 1
  assert_output --partial "#123"
}

@test "a patch carrying nothing functional, or only tooling, passes" {
  with_gh "$EMPTY" 0.4.26 0.4.25
  assert_success
  with_gh "$TOOLING" 0.4.26 0.4.25
  assert_success
  assert_output --partial "a patch release is right"
}

# is:issue is load-bearing and its absence made this gate blind. Measured
# against the live repository on 2026-09-09: `repo:… milestone:"0.7.3"` returns
# 0 issues where `repo:… is:issue milestone:"0.7.3"` returns 5, so the check
# reported nothing functional for every release it ever ran on.
@test "the query asks for is:issue, and still filters by the milestone" {
  with_gh "$EMPTY" 0.4.26 0.4.25
  run grep -q -- is:issue "$QUERY_LOG"
  assert_success
  run grep -q -- milestone: "$QUERY_LOG"
  assert_success
}

# R9 (#545): a parent project has sub-issues and ships through them, so it is
# not judged itself; an issue with none still is.
@test "a parent project with sub-issues is skipped, and a work package is not" {
  with_gh "$PARENT" 0.4.26 0.4.25
  assert_success
  assert_output --partial "a patch release is right"
  with_gh "$CHILD" 0.4.26 0.4.25
  assert_equal "$status" 1
  assert_output --partial "#126"
}

@test "the query asks for the sub-issues, so a parent can be told" {
  with_gh "$EMPTY" 0.4.26 0.4.25
  run grep -q -- subIssues "$QUERY_LOG"
  assert_success
}

# The previous release is the newest of the `v` and the `prod-` tags together,
# by version: the project's older tags are `prod-` (`prod-0.4.14` to
# `prod-0.10.1`), its newer ones `v` (`v0.10.1` onward).
@test "the previous release is the newest of the v and prod- tags, so a newer v tag is it" {
  git -C "$D/repo" -c user.email=t@t -c user.name=t commit -q --allow-empty -m base
  git -C "$D/repo" tag prod-0.4.25
  git -C "$D/repo" tag v0.5.1
  with_gh "$FUNCTIONAL" 0.5.2
  assert_equal "$status" 1
  assert_output --partial "#123"
}

@test "the previous release is found by version order across both prefixes, not by name" {
  git -C "$D/repo" -c user.email=t@t -c user.name=t commit -q --allow-empty -m base
  git -C "$D/repo" tag v0.4.9
  git -C "$D/repo" tag prod-0.4.10
  git -C "$D/repo" tag v0.4.2
  with_gh "$EMPTY" 0.5.0
  assert_success
  assert_output --partial "minor or major"
  with_gh "$FUNCTIONAL" 0.4.11
  assert_equal "$status" 1
}

# Under CHECK_RELEASE_STRICT=1 (Turpin's release-check hook) a check that cannot
# read the milestone cannot judge: exit 2, not a pass.
@test "strict: no gh is exit 2, where without it the check passes" {
  CHECK_RELEASE_STRICT=1 isolated 0.4.26 0.4.25
  assert_equal "$status" 2
  assert_output --partial "gh not available"
  assert_output --partial "cannot judge"
}

@test "strict: GitHub's answer being an error is exit 2, and without strict it passes" {
  cat > "$BIN/gh" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *"repo view"*) printf '%s\n' "delphside/tile-lite-elite" ;;
  *) echo "HTTP 502" >&2; exit 1 ;;
esac
STUB
  chmod +x "$BIN/gh"
  isolated 0.4.26 0.4.25
  assert_success
  assert_output --partial "was an error — skipping"
  CHECK_RELEASE_STRICT=1 isolated 0.4.26 0.4.25
  assert_equal "$status" 2
  assert_output --partial "was an error"
}

# #640: with a GraphQL error, gh exits non-zero and prints the whole response
# on stdout. Read as the list of functional issues, that refused a release
# whose milestone held none: a fault in reading reported as a judgement.
@test "a GraphQL error printed on stdout is a skip, never a refusal, and exit 2 under strict" {
  cat > "$BIN/gh" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *"repo view"*) printf '%s\n' "delphside/tile-lite-elite" ;;
  # gh skips --jq on an error and prints the raw body, so the stub does too.
  *) printf '%s\n' '{"data":{"search":{"nodes":[]}},"errors":[{"type":"FORBIDDEN","message":"Resource not accessible by personal access token"}]}'; exit 1 ;;
esac
STUB
  chmod +x "$BIN/gh"
  isolated 0.4.26 0.4.25
  assert_success
  assert_output --partial "skipping"
  refute_output --partial "carries functional change"
  assert_output --partial "Resource not accessible by personal access token"
  CHECK_RELEASE_STRICT=1 isolated 0.4.26 0.4.25
  assert_equal "$status" 2
  assert_output --partial "was an error"
}

@test "strict: a gh that cannot name the repository is exit 2, though the query would answer" {
  # Only `repo view` fails; the GraphQL call answers with nothing, which would
  # read as "nothing functional" and pass if the repository name were not checked.
  cat > "$BIN/gh" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *"repo view"*) exit 1 ;;
  *) exit 0 ;;
esac
STUB
  chmod +x "$BIN/gh"
  isolated 0.4.26 0.4.25
  assert_success
  assert_output --partial "could not name the repository — skipping"
  CHECK_RELEASE_STRICT=1 isolated 0.4.26 0.4.25
  assert_equal "$status" 2
  assert_output --partial "could not name the repository"
}

@test "strict: a readable milestone is judged as before" {
  CHECK_RELEASE_STRICT=1 with_gh "$EMPTY" 0.4.26 0.4.25
  assert_success
  CHECK_RELEASE_STRICT=1 with_gh "$FUNCTIONAL" 0.4.26 0.4.25
  assert_equal "$status" 1
}
