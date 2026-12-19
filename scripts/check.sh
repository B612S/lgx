#!/bin/sh
# Local gate before pushing: clippy, release build and the workspace tests.
# Platform helpers (Swift/Win32/Qt) and the server app are built by the
# platform packaging scripts, not here.
set -eu
cd "$(dirname "$0")/.."

cargo clippy --release --locked --workspace --all-targets -- -D warnings
cargo build --release --locked
cargo test --release --locked --workspace
echo "check: ok"
