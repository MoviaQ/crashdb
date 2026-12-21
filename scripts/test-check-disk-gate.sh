#!/bin/sh
# Testy skryptu scripts/check-disk-gate.sh na tymczasowych katalogach.

set -eu

GATE="scripts/check-disk-gate.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

expect_pass() {
    name="$1"
    dir="$TMP/pass-$name"
    mkdir -p "$dir"
    cat > "$dir/sample.rs"
    if ! sh "$GATE" "$dir" >/dev/null 2>&1; then
        echo "FAIL (expected pass): $name" >&2
        exit 1
    fi
}

expect_fail() {
    name="$1"
    dir="$TMP/fail-$name"
    mkdir -p "$dir"
    cat > "$dir/sample.rs"
    if sh "$GATE" "$dir" >/dev/null 2>&1; then
        echo "FAIL (expected fail): $name" >&2
        exit 1
    fi
}

# Przypadki czyste (nie powinny dawać fałszywych alarmów)
expect_pass "comments-and-dfs" <<'RS'
// std::fs::read("ignored")
/*
 * use std::{fs, io};
 * File::open("ignored")
 */
pub fn ok() -> usize {
    let x = 1; // see std::fs
    let _y = dfs::helper(x);
    x
}
RS

expect_pass "literals-and-raw-strings" <<'RS'
pub const MSG: &str = "do not use std::fs here";
pub const RAW: &str = r#"File::open("x") and fs::read"#;
pub const BYTE_STR: &[u8] = b"use std::{fs, io};";
pub const SLASH: char = '/';
pub const QUOTE: char = '"';
pub fn with_lifetime<'a>(s: &'a str) -> &'a str { s }
RS

# Pliki wewnątrz bramki są dozwolone
mkdir -p "$TMP/pass-disk/disk"
printf 'use std::fs::File;\n' > "$TMP/pass-disk/disk.rs"
printf 'use std::{fs, io};\n' > "$TMP/pass-disk/disk/mod.rs"
if ! sh "$GATE" "$TMP/pass-disk" >/dev/null 2>&1; then
    echo "FAIL (expected pass): disk.rs and disk/" >&2
    exit 1
fi

# Przypadki naruszające bramkę
expect_fail "direct-std-fs" <<'RS'
use std::fs::File;
RS

expect_fail "grouped-fs-import" <<'RS'
use std::{fs, io};
pub fn bad() { let _ = fs::read("x"); }
RS

expect_fail "grouped-fs-alias" <<'RS'
use std::{fs as f};
pub fn bad() { let _ = f::write("x", b""); }
RS

expect_fail "grouped-fs-leading-colons" <<'RS'
use ::std::{fs as f};
pub fn bad() { let _ = f::metadata("x"); }
RS

expect_fail "grouped-fs-file-options" <<'RS'
use std::{fs::File};
pub fn bad() { let _ = File::options().read(true).open("x"); }
RS

expect_fail "file-create-new" <<'RS'
pub fn bad() { let _ = File::create_new("x"); }
RS

expect_fail "multiline-grouped-import" <<'RS'
use std::{
    io,
    fs,
};
RS

expect_fail "inline-fs-call" <<'RS'
pub fn bad() { let _ = fs::metadata("x"); }
RS

expect_fail "block-comment-marker-in-string" <<'RS'
pub const START: &str = "/*";
pub fn bad() { let _ = std::fs::read("x"); }
RS

expect_fail "line-comment-marker-in-string" <<'RS'
pub fn bad() { let _ = "//"; let _ = fs::read("x"); }
RS

expect_fail "raw-string-before-violation" <<'RS'
pub const RAW: &str = r#"/*"#;
pub fn bad() { let _ = std::fs::read("x"); }
RS

echo "OK: wszystkie testy scripts/check-disk-gate.sh przeszły."
