#!/usr/bin/env bash
set -euo pipefail

# e2e-needed.sh <before> <head> — whether a push's e2e job runs the suite
# (delphside/programme#348, D4 and D5). Exits 0 when it must, 10 when there is
# nothing for it to test; anything else is an error, and CI then skips the e2e
# job, which the CI verdict reads as red. Skipping has a status of its own, not
# 1, so that a command failing under `set -e` can never read as "skip".
#
# **A commit that ships nothing carries its parent's verdict.** Its image is the
# one the previous tip built, so the suite would test what was tested already:
# the version bump after a release is the case that asked for this. But only
# where that test passed. A documents commit on top of a red e2e must not turn
# the tip green, so the suite is skipped only when nothing the push brings
# ships (`ships_since`, every commit and not only the tip) **and** the previous
# tip's CI verdict passed, read by the same board reader as every gate
# (`board-release.py checks`). A verdict still pending, missing or unreadable
# runs the suite.

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BOARD_RELEASE="${BOARD_RELEASE:-$HERE/../../programme/scripts/board/board-release.py}"
BOARD_PROFILE="${BOARD_PROFILE:-$HERE/../../programme/scripts/board/board-profile.py}"
# shellcheck source=shipping-paths.sh
source "$HERE/shipping-paths.sh"

[[ $# -eq 2 ]] || { echo "usage: e2e-needed.sh <before> <head>" >&2; exit 2; }
before="$1" head="$2"

if ships_since "$before" "$head"; then
  echo "The push brings a commit that ships: the suite runs."
  exit 0
fi

required=()
mapfile -t required < <("$BOARD_PROFILE" get release.required_checks || true)
if (( ${#required[@]} == 0 )); then
  echo "The profile's required_checks could not be read: the suite runs."
  exit 0
fi
if "$BOARD_RELEASE" checks "$before" --require "${required[@]}" > /dev/null 2>&1; then
  echo "Nothing the push brings ships, and the previous tip's CI verdict passed: the suite is not run."
  exit 10
fi
echo "Nothing the push brings ships, but the previous tip's CI verdict has not passed: the suite runs."
exit 0
