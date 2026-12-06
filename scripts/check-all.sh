#!/usr/bin/env bash
# Type-check for Linux, Windows and macOS (macOS uses a stub C compiler; check never links).
set -uo pipefail
cd "$(dirname "$0")/.."
rc=0
echo "== linux";   cargo clippy --all-targets -- -D warnings || rc=1
echo "== windows"; cargo clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings || rc=1
echo "== macos";   CC_aarch64_apple_darwin=$HOME/.local/fakecc/cc AR_aarch64_apple_darwin=$HOME/.local/fakecc/ar \
                   cargo clippy --target aarch64-apple-darwin --all-targets -- -D warnings || rc=1
exit $rc
