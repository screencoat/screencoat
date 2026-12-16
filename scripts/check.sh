#!/usr/bin/env bash
# Run every check of a pull request, fastest first: rustfmt, clippy, the
# macOS type check, rustdoc, the tests and cargo-deny. Stops at the first
# failure. CI runs this script on macOS and Windows.
#
# Usage: scripts/check.sh
#
# The macOS type check runs on a host that is not macOS and has the
# aarch64-apple-darwin target (rustup target add aarch64-apple-darwin),
# with its own target directory, target/macos-check. On macOS, the plain
# clippy step already checks the macOS code.
# cargo-deny runs when it is installed (cargo install --locked cargo-deny);
# CI runs it in its own job.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

step() {
  printf '\n== %s\n' "$*"
}

step "rustfmt"
cargo fmt --check

step "clippy"
cargo clippy --locked --workspace --all-targets -- -D warnings

macos_target=aarch64-apple-darwin
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "skip: macOS type check (the clippy step above checked the macOS code)"
elif ! rustup target list --installed 2>/dev/null | grep -qx "$macos_target"; then
  echo "skip: macOS type check (rustup target add $macos_target to run it)"
else
  step "clippy, macOS type check"
  target_dir=target/macos-check
  build="$target_dir/$macos_target/debug/build"
  # gpui-pre-apple writes its Metal shader file only on a macOS host.
  # Clippy only type-checks, so an empty file stands in for it. A first,
  # failing pass creates the crate's build directory.
  if ! ls "$build"/gpui-pre-apple-*/out/stitched_shaders.metal >/dev/null 2>&1; then
    CARGO_TARGET_DIR="$target_dir" cargo clippy --locked --workspace --all-targets \
      --target "$macos_target" >/dev/null 2>&1 || true
    for dir in "$build"/gpui-pre-apple-*/out; do
      [[ -d "$dir" ]] || continue
      [[ -e "$dir/stitched_shaders.metal" ]] || : > "$dir/stitched_shaders.metal"
    done
  fi
  CARGO_TARGET_DIR="$target_dir" cargo clippy --locked --workspace --all-targets \
    --target "$macos_target" -- -D warnings
fi

step "rustdoc"
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --document-private-items

step "tests"
cargo test --locked --workspace

if command -v cargo-deny >/dev/null 2>&1; then
  step "cargo-deny"
  cargo deny --locked check
else
  echo "skip: cargo-deny is not installed (cargo install --locked cargo-deny); CI runs it"
fi

printf '\nAll checks passed.\n'
