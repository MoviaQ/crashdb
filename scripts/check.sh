#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export RUSTFLAGS="-D warnings" RUSTDOCFLAGS="-D warnings"

step() {
  echo "==> $*"
  "$@"
}

code() {
  step cargo fmt --all --check
  step cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
  step cargo clippy --workspace --all-targets --locked -- -D warnings
  step cargo doc --workspace --all-features --no-deps --document-private-items --locked
  step python3 scripts/test_check_repo.py
  step python3 scripts/check_repo.py
  step sh scripts/test-check-disk-gate.sh
  step sh scripts/check-disk-gate.sh
}

tests() {
  step cargo test --workspace --all-features --locked --no-fail-fast
  step cargo test -p crashdb --locked --no-fail-fast
  step cargo test -p crashdb --test crash_scenarios --all-features --locked -- --nocapture
  step cargo test --workspace --all-features --locked --no-fail-fast --release
}

environment() {
  step cargo deny --all-features --locked check
  step zizmor --offline --strict-collection .github/workflows
}

coverage() {
  step cargo llvm-cov --workspace --all-features --locked --fail-under-lines 90
}

mutants() {
  local changes
  changes=$(mktemp)
  trap 'rm -f "$changes"' EXIT
  git diff "${BASE:-origin/main}...HEAD" > "$changes"
  step cargo mutants --in-diff "$changes" --no-shuffle -C --all-features -- --locked
  rm -f "$changes"
  trap - EXIT
}

case "${1:-local}" in
  local) code; tests ;;
  code | tests | environment | coverage | mutants) "$1" ;;
  *) echo "Unknown check: $1" >&2; exit 2 ;;
esac
