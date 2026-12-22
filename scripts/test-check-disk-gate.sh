#!/bin/sh
# Testy fail-closed bramki scripts/check-disk-gate.sh (POSIX sh).

set -eu

GATE="scripts/check-disk-gate.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

check() {
    expect="$1"
    name="$2"
    dir="$TMP/$expect-$name"
    mkdir -p "$dir"
    cat > "$dir/sample.rs"
    if [ "$expect" = "pass" ]; then
        sh "$GATE" "$dir" >/dev/null 2>&1 || { echo "FAIL (expected pass): $name" >&2; exit 1; }
    else
        ! sh "$GATE" "$dir" >/dev/null 2>&1 || { echo "FAIL (expected fail): $name" >&2; exit 1; }
    fi
}

check pass "clean-and-dfs" <<'RS'
pub fn ok(x: usize) -> usize { dfs::helper(x) }
RS

mkdir -p "$TMP/pass-disk/disk"
printf 'use std::fs::File;\n' > "$TMP/pass-disk/disk.rs"
printf 'use std::{fs, io};\n' > "$TMP/pass-disk/disk/mod.rs"
sh "$GATE" "$TMP/pass-disk" >/dev/null 2>&1 || { echo "FAIL (expected pass): disk.rs and disk/" >&2; exit 1; }

printf '%s\n' 'use std::fs::File;' | check fail "direct-std-fs"
printf '%s\n' 'use std::{fs, io};' | check fail "grouped-fs-import"
printf '%s\n' 'use std::{fs as f};' | check fail "grouped-fs-alias"
printf '%s\n' 'use ::std::{fs as f};' | check fail "grouped-fs-leading-colons"
printf '%s\n' 'let _ = File::options().read(true).open("x");' | check fail "file-options"
printf '%s\n' 'let _ = File::create_new("x");' | check fail "file-create-new"
printf '%s\n' 'let _ = fs::metadata("x");' | check fail "inline-fs-call"
printf '%s\n' '// std::fs::read("blocked fail-closed")' | check fail "comment-fail-closed"
check fail "multiline-grouped-import" <<'RS'
use std::{
    io,
    fs,
};
RS

echo "OK: wszystkie testy scripts/check-disk-gate.sh przeszły."
