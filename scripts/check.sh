#!/bin/sh
# Clippy and the unit tests, side by side: each has a target folder of its own, as Cargo lets
# only one at a time into the same. Runs in the dumbfw-build container.
set -eu
cd "$(dirname "$0")/.."
WORK=${WORK:-/work}
export CARGO_HOME="$WORK/cargo-home"
own=${CHECKOUT:+-$CHECKOUT}

CARGO_TARGET_DIR="$WORK/cargo-clippy$own" cargo clippy --locked --quiet --all-targets -- -D warnings >"$WORK/clippy$own.txt" 2>&1 &
clippy=$!
failed=
CARGO_TARGET_DIR="$WORK/cargo-target$own" cargo test --locked --quiet || failed="$failed tests"
wait $clippy || failed="$failed clippy"
cat "$WORK/clippy$own.txt"
[ -z "$failed" ] || { echo "CHECK FAILED:$failed"; exit 1; }
echo "CHECK OK"
