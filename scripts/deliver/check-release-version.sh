#!/usr/bin/env bash
set -euo pipefail

# check-release-version.sh — is the version about to be released the right
# *kind* of version for what is in it?
#
# A patch release may not carry functional change. The rule lives in
# docs/4.3.7-how-testing-and-release-work.md §4.2: a `functional` issue in
# the scope makes the release at least a minor.
#
# This checks rather than decides, deliberately. The version is set at the
# release build (docs/4.3.3 §1.2.4), with the scope in front of whoever sets it —
# earlier, and by someone who knows more, than any inference here could manage.
# What the choice needs is something that notices when it was wrong, which is
# the failure the old "edit Cargo.toml yourself afterwards" rule never got:
# every functional release the project shipped went out as a patch, and nothing
# said so.
#
# Usage:
#   ./scripts/deliver/check-release-version.sh 0.4.26
#   ./scripts/deliver/check-release-version.sh 0.4.26 0.4.25   # explicit predecessor
#
# Exit 0 if the version is fine, or cannot be judged and CHECK_RELEASE_STRICT is
# not set; 1 if it is wrong; 2 under CHECK_RELEASE_STRICT=1 where it cannot read
# the milestone (below).
#
# **By default it never fails for want of information.** No milestone, no
# previous release, no `gh`, no network — all of those print why and pass. A
# release must not be blocked because GitHub is unreachable; the check exists to
# catch a mistake, not to add a dependency to shipping.
#
# **Under CHECK_RELEASE_STRICT=1 it refuses instead** where it cannot read the
# milestone (no `gh`, no repository name, GitHub's answer an error): exit 2, a
# check that could not judge (docs/1.10). Turpin's `release-check` hook sets it,
# because there the check is a gate, and a gate that cannot look must not pass.
# No previous release still passes: that is a first release, not a failure to look.
STRICT="${CHECK_RELEASE_STRICT:-}"

# could_not_read MESSAGE: skip, or under strict mode refuse.
could_not_read() {
  if [[ -n "$STRICT" ]]; then
    echo "check-release-version: $1, so it cannot judge $VERSION" >&2
    exit 2
  fi
  echo "check-release-version: $1 — skipping"
  exit 0
}

# The value of the **Type of change** issue field that means a user could
# notice. It was a label until 2026-08-26; see the programme's docs/1.2 2.6.
FUNCTIONAL='IN("functional")' 

if [[ "${1:-}" == "-h" || "${1:-}" == "--help" ]]; then
  cat <<'EOF'
usage: check-release-version.sh <version> [previous-version]

Checks whether <version> is the right kind of release given what its
milestone contains: a patch may not carry functional change
(docs/4.3.7 §4.2, "Decide whether the app version moves").

Exits 1 (wrong) only when:
  - <version> is a patch bump over its predecessor, and the milestone
    named for it holds an issue whose "Type of change" is functional
    -> "check-release-version: X.Y.Z is a patch release, but its
        milestone carries functional change: ..."

Exits 2 (could not judge) when:
  - CHECK_RELEASE_STRICT=1 and gh is missing, cannot name the repository, or
    GitHub's answer is an error
  - no version is given
  - <version> is not an X.Y.Z version
    -> "error: 'X' is not an X.Y.Z version"

Otherwise exits 0 and prints why it passed or skipped: no previous
release to compare against, gh unavailable (unless CHECK_RELEASE_STRICT=1), a minor/major bump (fixes
are allowed there), or nothing functional found in the milestone.
EOF
  exit 0
fi

VERSION="${1:-}"
if [[ -z "$VERSION" ]]; then
  echo "usage: check-release-version.sh <version> [previous-version]" >&2
  exit 2
fi

if [[ ! "$VERSION" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
  echo "error: '$VERSION' is not an X.Y.Z version" >&2
  exit 2
fi
this_major="${BASH_REMATCH[1]}"
this_minor="${BASH_REMATCH[2]}"
this_patch="${BASH_REMATCH[3]}"

# The predecessor: given, or the newest `vX.Y.Z` or `prod-X.Y.Z` tag, by version. `|| true` on both the
# tag listing and the sort, because an unguarded pipeline that matches nothing
# exits non-zero under `set -o pipefail` and would abort a deploy — which has
# happened twice on this project.
PREVIOUS="${2:-}"
if [[ -z "$PREVIOUS" ]]; then
  PREVIOUS="$(git tag --list 'v[0-9]*' 'prod-[0-9]*' 2>/dev/null \
    | sed -E 's/^(v|prod-)//' \
    | sort -t. -k1,1n -k2,2n -k3,3n \
    | tail -1 || true)"
fi

if [[ -z "$PREVIOUS" ]]; then
  echo "check-release-version: no previous release to compare against — skipping"
  exit 0
fi

if [[ ! "$PREVIOUS" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
  echo "check-release-version: previous release '$PREVIOUS' is not an X.Y.Z version — skipping"
  exit 0
fi
prev_major="${BASH_REMATCH[1]}"
prev_minor="${BASH_REMATCH[2]}"

# Only a patch release can be wrong in the way this looks for. A minor or major
# release is allowed to contain fixes; a patch release is not allowed to contain
# functionality.
if [[ "$this_major" != "$prev_major" || "$this_minor" != "$prev_minor" ]]; then
  echo "check-release-version: $VERSION is a minor or major release — functional change is expected"
  exit 0
fi
: "$this_patch"

if ! command -v gh > /dev/null 2>&1; then
  could_not_read "gh not available"
fi

# Milestones are named for the version they ship. `|| ISSUES_RC=$?` so an API failure,
# an expired token or no network does not abort here under `set -e`: the failure
# is caught below, where it is a skip by default and exit 2 under
# CHECK_RELEASE_STRICT=1 (`could_not_read`). The check exists to catch a
# mistake, not to add a dependency to shipping, except where Turpin's gate sets
# strict.
#
# **`is:issue` is load-bearing, and its absence made this gate blind.** Without
# it the milestone qualifier matches nothing at all: measured 2026-09-09 against
# milestone 0.7.3, which holds five issues — `repo:… milestone:"0.7.3"` returns
# **0**, and `repo:… is:issue milestone:"0.7.3"` returns **5**. `type: ISSUE` in
# the GraphQL argument is not the same filter and does not substitute for it.
#
# So this check reported *nothing functional* for every release it has ever run
# on, because it always found nothing to judge. It could not fail. The unit
# tests did not catch it because they stub `gh` and feed the parser a canned
# response — they prove the code can read an answer it is handed, never that the
# query returns one.
#
# **GraphQL, because REST cannot see an issue field.** The type of change moved
# from a label to a field on 2026-08-26, and `gh api repos/.../issues` returns
# labels and nothing else. Search filters by milestone server-side; the field
# values come back on each result and are matched exactly, so this no longer
# depends on a label spelling.
# **A parent project is skipped** (R9, #545): it has sub-issues, carries no
# milestone of its own, and its work packages are what ship, each judged here.
# `subIssues.totalCount` is how the board tooling tells one (`board/sources.py`
# reads the same field).
NWO="$(gh repo view --json nameWithOwner -q .nameWithOwner 2>/dev/null || true)"
# An empty name would send an unscoped search, so it is a failed read too.
[[ -n "$NWO" ]] || could_not_read "gh could not name the repository"
ISSUES_RC=0
ISSUES="$(gh api graphql -f query="{
  search(query: \"repo:$NWO is:issue milestone:\\\"$VERSION\\\"\", type: ISSUE, first: 100) {
    nodes { ... on Issue { number title
      subIssues(first: 1) { totalCount }
      issueFieldValues(first: 10) {
        nodes { ... on IssueFieldSingleSelectValue {
                  value field { ... on IssueFieldCommon { name } } } } } } } } }" \
  --jq "[.data.search.nodes[]
          | select((.subIssues.totalCount // 0) == 0)
          | select([.issueFieldValues.nodes[]? | select(.field.name == \"Type of change\") | .value]
                   | any($FUNCTIONAL))
          | \"#\(.number) \(.title)\"] | .[]" 2>/dev/null)" || ISSUES_RC=$?
# A failed read is never a judgement (#640): with a GraphQL error, gh exits
# non-zero and prints the whole response on stdout, which would otherwise be
# read as the list of functional issues. It skips, or under strict exits 2.
if [[ "$ISSUES_RC" != 0 ]]; then
  # Name the error where the body gh printed carries one (errors[].message).
  WHY="$(jq -r '[.errors[]?.message] | join("; ")' <<<"$ISSUES" 2>/dev/null || true)"
  could_not_read "GitHub's answer for milestone $VERSION was an error${WHY:+ ($WHY)}"
fi

if [[ -z "$ISSUES" ]]; then
  echo "check-release-version: nothing functional in milestone $VERSION — a patch release is right"
  exit 0
fi

echo "check-release-version: $VERSION is a patch release, but its milestone carries functional change:" >&2
printf '  %s\n' "$ISSUES" >&2
cat >&2 <<EOF

A patch release may not carry functional change. Either:

  - the version should be at least the next minor — see docs/4.3.7 §4.2,
    "Decide whether the app version moves"; or
  - the issues' "Type of change" is wrong, and these are fixes rather than
    functionality.

Nothing here is automatic on purpose: which of those it is, is a judgement.
EOF
exit 1
