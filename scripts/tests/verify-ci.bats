#!/usr/bin/env bats

# verify.sh's "CI passed for HEAD" check (delphside/programme#348): it asks the
# board for HEAD's CI verdict, the reader Turpin's `ci-passed` uses, and fails
# where the required checks cannot be read rather than asking about none, which
# the board answers as a pass.
#
# Run in a fixture repository whose programme/scripts/board holds stubs, so the
# check's verdict is about the check, not about GitHub.

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  VERIFY="$BATS_TEST_DIRNAME/../deliver/verify.sh"
  F="$BATS_TEST_TMPDIR/repo"
  git init -q "$F"
  git -C "$F" -c user.email=t@t -c user.name=t commit -q --allow-empty -m one
  B="$F/programme/scripts/board"; mkdir -p "$B" "$BATS_TEST_TMPDIR/bin"
  cat > "$B/board-profile.py" <<'STUB'
#!/usr/bin/env bash
[[ -n "${NO_CHECKS:-}" ]] && { echo "profile: no key" >&2; exit 70; }
printf 'check\ne2e\n'
STUB
  cat > "$B/board-release.py" <<'STUB'
#!/usr/bin/env bash
echo "$*" > "$BATS_TEST_TMPDIR/ASKED"
[[ "${VERDICT:-pass}" == pass ]] && { echo '{"passed":true,"checks":{},"failures":[]}'; exit 0; }
echo '{"passed":false,"checks":{"e2e":"failure"},"failures":["check e2e is failure on abc"]}'; exit 1
STUB
  printf '#!/usr/bin/env bash\nexit 0\n' > "$BATS_TEST_TMPDIR/bin/gh"
  chmod +x "$B"/* "$BATS_TEST_TMPDIR/bin/gh"
}

check() {
  run bash -c '
    cd "$1"; PATH="$3:$PATH"
    source <(sed -n "/^check_ci()/,/^}/p" "$2")
    pass() { echo "PASS $2"; }; fail() { echo "FAIL $2"; echo "${3:-}"; }
    check_ci' _ "$F" "$VERIFY" "$BATS_TEST_TMPDIR/bin"
}

@test "a passed verdict passes, asked about HEAD's full SHA and the profile's checks" {
  check
  assert_line --regexp '^PASS '
  run cat "$BATS_TEST_TMPDIR/ASKED"
  assert_output "checks $(git -C "$F" rev-parse HEAD) --require check e2e"
}

@test "a verdict not passed fails, naming the check" {
  VERDICT=fail check
  assert_line --regexp '^FAIL '
  assert_output --partial "check e2e is failure"
}

@test "required checks that cannot be read fail, without asking the board" {
  NO_CHECKS=1 check
  assert_line --regexp '^FAIL .*required_checks'
  assert [ ! -f "$BATS_TEST_TMPDIR/ASKED" ]
}
