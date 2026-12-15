#!/usr/bin/env bash
# Set the version of this checkout for a release build, and print it.
#
# The version is X.Y from [workspace.package] version in Cargo.toml, and the
# patch given as the argument: the run number of the Release workflow. So
# 0.3.0 in Cargo.toml and run 17 give 0.3.17. To release 0.4, change X.Y in
# Cargo.toml; its patch is not used.
# The script writes the version in Cargo.toml, and cargo writes it in
# Cargo.lock, because `cargo build --locked` needs the two to agree.
#
# Usage: scripts/release-version.sh PATCH
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

patch="${1:-}"
if [[ ! "$patch" =~ ^[0-9]+$ ]]; then
  echo "usage: scripts/release-version.sh PATCH (a number)" >&2
  exit 1
fi

# No end-of-line anchor: a Windows checkout can end the lines with CR.
current="$(sed -n '/^\[workspace\.package\]/,/^\[/ s/^version = "\([^"]*\)".*/\1/p' Cargo.toml)"
if [[ ! "$current" =~ ^([0-9]+\.[0-9]+)\.[0-9]+$ ]]; then
  echo "Cargo.toml has no X.Y.Z version in [workspace.package]: '$current'" >&2
  exit 1
fi
version="${BASH_REMATCH[1]}.$patch"

sed "/^\[workspace\.package\]/,/^\[/ s/^version = \"$current\"/version = \"$version\"/" Cargo.toml > Cargo.toml.new
mv Cargo.toml.new Cargo.toml
# Changes only the versions of the workspace's own crates.
cargo update --workspace --quiet >&2
echo "$version"
