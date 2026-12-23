#!/usr/bin/env bash
set -euo pipefail

# merge-to-release.sh — merge a project's pull request into a release branch,
# but only when CI has actually answered for it. #344 R4, R5, from #144.
#
# **Deploy is the last responsible moment; merge is the cheapest one.** The
# change is still in one person's head and nothing has been built on top. The
# e2e job went red on `0cc012e` and `ea8ff8e` was merged over it two days later
# without anybody noticing, because a branch's own push runs are green when e2e
# **did not run**, not because it passed.
#
# **The check is here rather than in a hook** because a push happens for reasons
# other than merging, and a gate that fires on the wrong occasions is one people
# learn to bypass. Doing the merge *through* this keeps the check attached to
# the act it is about.
#
# **Two questions, and the second is the one that gets forgotten:**
#
#   1. the pull request's own run is green — that is the run which exercises
#      e2e for a branch;
#   2. the release branch's **current tip** is green — otherwise a good change
#      is merged onto rubble and inherits the blame.
#
# No pull request's run ever tests the combination: it tests its branch against
# its base at that moment. So (2) is not paranoia, it is the only thing standing
# between "each part was fine" and "the whole is fine".
#
# (1) is asked through `ci-status.sh`, naming the pull request's run. (2) is the
# tip's **CI verdict**, the one answer every gate and report asks for
# (delphside/programme#348): `board-release.py checks`, which reads the run the
# technical profile's `[release.verdict]` names and the checks it requires, so
# this gate and Turpin's `ci-passed` cannot answer differently about a commit.
#
# Usage:
#   ./scripts/deliver/merge-to-release.sh <pr-number>
#   ./scripts/deliver/merge-to-release.sh <pr-number> --check-only
#   ./scripts/deliver/merge-to-release.sh <pr-number> --allow-missing-run
#
# Exits 0 on a completed merge (or a passing --check-only), 1 on a refusal,
# 2 on a usage error.

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_NWO="${REPO_NWO:-delphside/tile-lite-elite}"
CI_STATUS="${CI_STATUS:-$HERE/ci-status.sh}"
# Overridable for the same reason `CI_STATUS` is: the tests need to know they
# were called without reaching GitHub.
BOARD_RELEASE="${BOARD_RELEASE:-$HERE/../../programme/scripts/board/board-release.py}"
BOARD_PROFILE="${BOARD_PROFILE:-$HERE/../../programme/scripts/board/board-profile.py}"
SYNC_PR_STATE="${SYNC_PR_STATE:-$HERE/../../programme/scripts/board/board-pr-state.py}"

PR=""
CHECK_ONLY=0
ALLOW_MISSING=0

while (( $# > 0 )); do
  case "$1" in
    --check-only)        CHECK_ONLY=1 ;;
    --allow-missing-run) ALLOW_MISSING=1 ;;
    -h|--help)
      cat <<'EOF'
usage: merge-to-release.sh <pr-number>
       merge-to-release.sh <pr-number> --check-only
       merge-to-release.sh <pr-number> --allow-missing-run

Merges a project's pull request into a release branch, but only once
CI has actually answered both for the pull request itself and for the
release branch's current tip. See the header comment above for why
both questions matter (#144, #344 R4/R5).

Exits 2 (usage error) when:
  - no pull request number is given
    -> "usage: merge-to-release.sh <pr-number> ..."
  - an unrecognised '-' option is given
    -> "error: unknown option ..."
  - more than one pull request is given
    -> "error: one pull request at a time"
  - the given value isn't a number
    -> "error: '...' is not a pull request number"

Refuses (exit 1) when:
  - the pull request can't be read from GitHub
    -> "error: cannot read pull request #... from ..."
  - it isn't OPEN, or is still a draft
    -> "error: #... is CLOSED/MERGED, not OPEN." / "... is a draft ..."
  - it doesn't target a release/* branch
    -> "error: #... targets '...', which is not a release branch."
  - the release branch's current tip can't be read
    -> "error: cannot read the tip of ..."
  - the pull request's own run, or the release branch tip's CI verdict
    (the run the technical profile's [release.verdict] names), is
    missing (unless --allow-missing-run) or did not pass CI
    -> "error: refusing — a missing run is not a passing one." /
       "error: refusing — ... did not pass CI."

With --check-only, exits 0 after both checks pass without merging.
Otherwise merges with --merge --delete-branch (never --rebase — see
the header comment on why a rebase here would invalidate the very
runs just checked).
EOF
      exit 0
      ;;
    -*) echo "error: unknown option $1" >&2; exit 2 ;;
    *)  [[ -z "$PR" ]] || { echo "error: one pull request at a time" >&2; exit 2; }
        PR="$1" ;;
  esac
  shift
done

[[ -n "$PR" ]] || { echo "usage: merge-to-release.sh <pr-number> [--check-only] [--allow-missing-run]" >&2; exit 2; }
[[ "$PR" =~ ^[0-9]+$ ]] || { echo "error: '$PR' is not a pull request number" >&2; exit 2; }

# One call for everything about the pull request. Asking separately invites the
# two answers to describe different moments.
PR_JSON="$(gh pr view "$PR" -R "$REPO_NWO" \
  --json number,headRefName,headRefOid,baseRefName,state,isDraft 2>/dev/null || true)"
[[ -n "$PR_JSON" ]] || { echo "error: cannot read pull request #$PR from $REPO_NWO" >&2; exit 1; }

HEAD_REF="$(printf '%s' "$PR_JSON" | jq -r .headRefName)"
HEAD_SHA="$(printf '%s' "$PR_JSON" | jq -r .headRefOid)"
BASE_REF="$(printf '%s' "$PR_JSON" | jq -r .baseRefName)"
PR_STATE="$(printf '%s' "$PR_JSON" | jq -r .state)"
IS_DRAFT="$(printf '%s' "$PR_JSON" | jq -r .isDraft)"

echo "==> #$PR: $HEAD_REF -> $BASE_REF ($(printf '%s' "$HEAD_SHA" | cut -c1-7))"

[[ "$PR_STATE" == "OPEN" ]] || { echo "error: #$PR is $PR_STATE, not OPEN." >&2; exit 1; }
[[ "$IS_DRAFT" == "false" ]] || { echo "error: #$PR is a draft. Mark it ready first." >&2; exit 1; }

# **This script is only for release branches.** Merging into `main` goes through
# the ordinary path, where `deploy.sh`'s gate is the backstop; there is no
# release branch tip to be red, so the second question would have no meaning.
if [[ "$BASE_REF" != release/* ]]; then
  echo "error: #$PR targets '$BASE_REF', which is not a release branch." >&2
  echo "       This script exists for merges into release/*, where the tip's own" >&2
  echo "       run is what the next merge is judged against. Use the ordinary path." >&2
  exit 1
fi

# The release branch's tip *as GitHub has it*, not as this checkout has it. The
# merge happens on GitHub, so the tip that matters is GitHub's.
BASE_SHA="$(gh api "repos/$REPO_NWO/git/ref/heads/$BASE_REF" --jq .object.sha 2>/dev/null || true)"
[[ -n "$BASE_SHA" ]] || { echo "error: cannot read the tip of $BASE_REF" >&2; exit 1; }

# Absence is announced, never swallowed. "No run found" reading as success is
# the exact shape that let 0.5.0 through — `deploy.sh` says it out loud for the
# same reason. Here it also **refuses**, because a merge is cheap to retry and a
# release branch with an unjudged commit on it is not.
run_present() {  # $1 = event[:branch], $2 = sha
  local spec="$1" sha="$2" event="${1%%:*}" branch=""
  [[ "$spec" == *:* ]] && branch="${spec#*:}"
  gh run list -R "$REPO_NWO" --commit "$sha" --workflow CI --limit 30 \
    --json event,headBranch --jq '.[] | [.event, .headBranch] | @tsv' 2>/dev/null \
    | awk -F'\t' -v e="$event" -v b="$branch" \
        'b == "" ? $1 == e : ($1 == e && $2 == b) { found = 1 } END { exit !found }'
}

judge() {  # $1 = what, $2 = run spec, $3 = sha
  local what="$1" spec="$2" sha="$3"
  if ! run_present "$spec" "$sha"; then
    echo "==> No '$spec' run for $what ($(printf '%s' "$sha" | cut -c1-7)) — nothing to check there"
    if (( ALLOW_MISSING )); then
      echo "    continuing anyway (--allow-missing-run)"
      return 0
    fi
    echo "error: refusing — a missing run is not a passing one." >&2
    echo "       --allow-missing-run if you have decided it is genuinely absent." >&2
    return 1
  fi
  if ! "$CI_STATUS" --run "$spec" --require e2e "$sha"; then
    echo "error: refusing — $what did not pass CI." >&2
    return 1
  fi
  echo "==> $what: '$spec' passed, with e2e"
}

# The tip's CI verdict: each required check from the source the profile names.
# A check with no result (`missing`) is the absence R5 refuses, unless
# --allow-missing-run; anything else but `success` refuses outright.
judge_tip() {  # $1 = sha
  local sha="$1" required=() out status=0 bad missing
  mapfile -t required < <("$BOARD_PROFILE" get release.required_checks || true)
  (( ${#required[@]} )) || { echo "error: the profile's required_checks could not be read" >&2; return 1; }
  # The repository gh is asked about, so the verdict is read from the same one.
  out="$(TURPIN_GH_REPO="$REPO_NWO" "$BOARD_RELEASE" checks "$sha" --require "${required[@]}")" || status=$?
  if (( status == 0 )); then
    echo "==> the tip of $BASE_REF: its CI verdict passed"
    return 0
  fi
  bad="$(printf '%s' "$out" | jq -r '(.checks // {}) | to_entries[] | select(.value != "success" and .value != "missing") | "\(.key) \(.value)"' 2>/dev/null || true)"
  missing="$(printf '%s' "$out" | jq -r '(.checks // {}) | to_entries[] | select(.value == "missing") | .key' 2>/dev/null || true)"
  if (( status == 1 )) && [[ -z "$bad" && -n "$missing" ]]; then
    echo "==> No result for the tip of $BASE_REF ($(printf '%s' "$sha" | cut -c1-7)) in the verdict's source: $(echo $missing)"
    if (( ALLOW_MISSING )); then
      echo "    continuing anyway (--allow-missing-run)"
      return 0
    fi
    echo "error: refusing — a missing run is not a passing one." >&2
    echo "       --allow-missing-run if you have decided it is genuinely absent." >&2
    return 1
  fi
  echo "error: refusing — the tip of $BASE_REF did not pass CI: ${bad:-$out}" >&2
  return 1
}

judge "the pull request" "pull_request" "$HEAD_SHA"
judge_tip "$BASE_SHA"

if (( CHECK_ONLY )); then
  echo "==> Both checks passed. Not merging (--check-only)."
  exit 0
fi

# Rebase, not fast-forward. The byte-for-byte guarantee belongs to the *release
# branch's* merge into `main` (#344 R8) — here the tip is going to be rehearsed
# afterwards anyway, so a linear history is worth more than a preserved SHA.
# **A merge, not a rebase, and the difference is not cosmetic.** `--rebase`
# rewrites the pull request's commits onto the base, which does three things this
# flow cannot afford:
#
#   1. **The commit CI passed is not the commit that lands.** #338 was tested as
#      `21d40b2` and landed as `fa25f7a`, with a different tree. Its run proved a
#      commit that never existed on the release branch.
#   2. **It breaks the commit stamp.** `check-commit-stamp.sh` reads the version
#      from the tree *at that commit*, so a branch cut when `main` was `0.7.3` is
#      self-consistent until a rebase drops it onto a `0.8.0` tree — at which
#      point its subject is wrong, and wrong only after the merge, where no test
#      can see it. That is exactly what `fa25f7a` did.
#   3. **It forces project branches to sit on the release branch**, because only
#      then is the rebase a no-op. That couples them: descoping one package means
#      untangling it from the history of every package rebased after it.
#
# A merge preserves each commit's own tree, so the stamps stay valid, the tested
# SHA is the landed SHA, and project branches stay on `main` — independent, and
# descopable by recreating the release branch without them.
#
# Measured 2026-09-09: a commit stamped `app 0.7.9` over its own tree, merged
# `--no-ff` into a `0.8.0` branch, still passes `check-commit-stamp.sh`.
#
# The cost is a merge commit on the release branch, and therefore on `main` after
# the fast-forward. `--ff-only` is unaffected: `main` remains an ancestor.
#
# `--delete-branch` stays. The branch has served its purpose once the release
# branch carries it, and leaving it invites a second merge of the same work.
echo "==> Merging #$PR into $BASE_REF"
gh pr merge "$PR" -R "$REPO_NWO" --merge --delete-branch
echo "==> Merged. $BASE_REF now has a new tip — its run is what the next merge is judged against."

# **The board's `PR State` is derived, and a merge is when it goes stale.**
# Nothing sets it by hand -- `board-pr-state.py` reads it from GitHub, because
# the `approved` and `awaiting-review` labels were deleted in #219 for being a
# second store for what GitHub already knew, and #338 and #341 then sat in
# *Approved* after both had merged.
#
# **The gap is between a merge and the next `verify.sh`**, which corrects it as
# `check_prstate`. Nothing runs in between, so the board says *Approved* for
# however long that is -- #401 did on 2026-09-22 and the owner noticed before
# any script did.
#
# Here rather than on a timer, because a merge is the trigger and a timer would
# be a schedule for something with an obvious event. Non-fatal: the merge has
# already happened and cannot be undone by a board field, so a failure here
# prints and the script still reports success.
if [ -x "$SYNC_PR_STATE" ]; then
  echo "==> Correcting the board's PR State"
  if ! "$SYNC_PR_STATE"; then
    echo "note: the board was not corrected — run programme/scripts/board/board-pr-state.py" >&2
  fi
fi
