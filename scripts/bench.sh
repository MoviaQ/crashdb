#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked -p crashdb-bench
bin="${CARGO_TARGET_DIR:-target}/release/crashdb-bench"
pid=""
cleanup() {
  if [[ -n "$pid" ]]; then
    rm -rf "target/bench-data-$pid"
  fi
}
stop() {
  local code=$1
  if [[ -n "$pid" ]]; then
    kill -TERM "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  exit "$code"
}
trap cleanup EXIT
trap 'stop 130' INT
trap 'stop 143' TERM
"$bin" "$@" &
pid=$!
wait "$pid"
