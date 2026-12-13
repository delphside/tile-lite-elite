#!/usr/bin/env bats

# The toolchain versions the Dockerfile pins equal the crate versions they have
# to match, in Cargo.lock.
#
# The Dockerfile installs `dioxus-cli` and `wasm-bindgen-cli` at literal
# versions: `Cargo.lock` is not in the build context at the layer that installs
# them, and moving the COPY earlier would break the caching that makes the layer
# worth having. So the versions are repeated there, and this checks the copies.
# The dev setup script and `.claude/cloud-setup.sh` read both from `Cargo.lock`
# and repeat nothing.
#
# **dx is compared exactly, against the lock.** `dx` checks its own version
# against the resolved `dioxus` crate and logs
# "dx and dioxus versions are incompatible!" on any difference. A check "to
# minor", against the range in `crates/ui/Cargo.toml`, passed while `dx build`
# complained (2026-09-02), so this reads what `dx` reads.
#
# Each check reads from PINS_ROOT, the repository by default, so a case can
# point it at a copy with one pin wrong and show the check refuse.

setup() {
  bats_load_library bats-support
  bats_load_library bats-assert
  PINS_ROOT="${PINS_ROOT:-$(cd "$BATS_TEST_DIRNAME/../.." && pwd)}"
}

# The version of a crate as Cargo.lock resolves it.
locked_version() {
  awk -v crate="$1" '$0 == "name = \"" crate "\"" { getline; gsub(/version = |"/, ""); print; exit }' "$PINS_ROOT/Cargo.lock"
}

# The version a Dockerfile `cargo install TOOL --version V` pins.
dockerfile_pin() {
  grep -oP "cargo install $1 --version \K[0-9][0-9.]*" "$PINS_ROOT/Dockerfile" | head -1
}

# pin_agrees <tool> <crate>: say what disagrees, and fail if anything does.
pin_agrees() {
  local tool="$1" crate="$2" want got
  want="$(locked_version "$crate")"
  got="$(dockerfile_pin "$tool")"
  [ -n "$want" ] || { echo "no $crate in Cargo.lock"; return 1; }
  [ -n "$got" ] || { echo "no 'cargo install $tool --version' in the Dockerfile"; return 1; }
  [ "$want" = "$got" ] || { echo "Dockerfile pins $tool $got; Cargo.lock resolves $crate $want"; return 1; }
}

@test "the Dockerfile's dioxus-cli is exactly the dioxus Cargo.lock resolves" {
  run pin_agrees dioxus-cli dioxus
  assert_success
}

@test "the Dockerfile's wasm-bindgen-cli is exactly the wasm-bindgen Cargo.lock resolves" {
  run pin_agrees wasm-bindgen-cli wasm-bindgen
  assert_success
}

# A copy of the two files the check reads, with `sed` applied to the Dockerfile.
broken_copy() {
  local dir="$BATS_TEST_TMPDIR/copy"
  mkdir -p "$dir"
  cp "$PINS_ROOT/Cargo.lock" "$dir/Cargo.lock"
  sed -E "$1" "$PINS_ROOT/Dockerfile" > "$dir/Dockerfile"
  echo "$dir"
}

@test "a Dockerfile dx one patch version off the lock is refused" {
  local dir
  dir="$(broken_copy 's/(dioxus-cli --version )0\.7\.10/\10.7.9/')"
  PINS_ROOT="$dir" run pin_agrees dioxus-cli dioxus
  assert_failure
  assert_output --partial "Dockerfile pins dioxus-cli 0.7.9"
}

@test "a Dockerfile wasm-bindgen-cli off the lock is refused" {
  local dir
  dir="$(broken_copy 's/(wasm-bindgen-cli --version )0\.2\.130/\10.2.129/')"
  PINS_ROOT="$dir" run pin_agrees wasm-bindgen-cli wasm-bindgen
  assert_failure
  assert_output --partial "Dockerfile pins wasm-bindgen-cli 0.2.129"
}

@test "a Dockerfile with no pin for the tool is refused, not passed" {
  local dir
  dir="$(broken_copy 's/cargo install dioxus-cli --version [0-9.]+/cargo install dioxus-cli/')"
  PINS_ROOT="$dir" run pin_agrees dioxus-cli dioxus
  assert_failure
}
