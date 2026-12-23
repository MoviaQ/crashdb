#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export RUSTFLAGS="-D warnings" RUSTDOCFLAGS="-D warnings"

krok() {
  echo "==> $*"
  "$@"
}

kod() {
  krok cargo fmt --all --check
  krok cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
  krok cargo doc --workspace --all-features --no-deps --document-private-items --locked
  krok python3 scripts/test_check_repo.py
  krok python3 scripts/check_repo.py
  krok sh scripts/test-check-disk-gate.sh
  krok sh scripts/check-disk-gate.sh
}

testy() {
  krok cargo test --workspace --all-features --locked --no-fail-fast
  krok cargo test --workspace --all-features --locked --no-fail-fast --release
}

otoczenie() {
  krok cargo deny --all-features --locked check
  krok zizmor --offline --strict-collection .github/workflows
}

pokrycie() {
  krok cargo llvm-cov --workspace --all-features --locked --fail-under-lines 90
}

mutanty() {
  local zmiany
  zmiany=$(mktemp)
  trap 'rm -f "$zmiany"' RETURN
  git diff "${BASE:-origin/main}...HEAD" > "$zmiany"
  krok cargo mutants --in-diff "$zmiany" --no-shuffle -- --locked
}

case "${1:-lokalnie}" in
  lokalnie) kod; testy ;;
  kod | testy | otoczenie | pokrycie | mutanty) "$1" ;;
  *) echo "Nieznane sprawdzenie: $1" >&2; exit 2 ;;
esac
