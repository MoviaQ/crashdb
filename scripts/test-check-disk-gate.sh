#!/bin/sh

set -eu

GATE="scripts/check-disk-gate.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

check() {
    expect="$1"
    name="$2"
    dir="$TMP/$expect-$name"
    mkdir -p "$dir"
    # The gate now requires disk.rs to exist; create a minimal one.
    printf 'pub fn placeholder() {}\n' > "$dir/disk.rs"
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
sh "$GATE" "$TMP/pass-disk/" >/dev/null 2>&1 || { echo "FAIL (expected pass): trailing slash" >&2; exit 1; }

printf '%s\n' 'use std :: fs :: File;' | check fail "spaces-around-colons-import"
printf '%s\n' 'let _ = fs :: read("x");' | check fail "spaces-around-colons-fs-call"
printf '%s\n' 'use std::os::unix::fs;' | check fail "nested-fs-import-without-tail"
check fail "multiline-grouped-import-with-spaces" <<'RS'
use std :: {
    io,
    fs,
};
RS
check fail "newline-around-colons" <<'RS'
let _ = std ::
    fs::read("x");
RS
check fail "newline-after-file-colons" <<'RS'
let _ = File::
    open("x");
RS
check fail "newline-in-grouped-import" <<'RS'
use
std::{
    fs,
};
RS
check fail "block-comment-between-tokens" <<'RS'
use std::/*x*/fs as q;
let _ = q::read("x");
RS
check fail "line-comment-between-tokens" <<'RS'
use std:: // comment
    fs as q;
RS
check fail "string-with-slashes-before-split-tokens" <<'RS'
let s = "https://example.com"; let _ = std ::
    fs::read(s);
RS
check fail "char-quote-before-split-tokens" <<'RS'
let c = '"'; let _ = std ::
    fs::read("x");
RS
check fail "escaped-quote-char-before-split-tokens" <<'RS'
let q = '\"';
let _ = std ::
    fs::read("x");
RS
check fail "escaped-backslash-char-before-split-tokens" <<'RS'
let q = '\\';
let _ = std ::
    fs::read("x");
RS
check fail "byte-escaped-quote-char-before-split-tokens" <<'RS'
let q = b'\"';
let _ = std ::
    fs::read("x");
RS
check fail "raw-identifiers-in-fs-import" <<'RS'
use std::r#fs as q;
let _ = r#std::r#fs::r#File::r#open("x");
RS
check fail "grouped-import-without-space-after-use" <<'RS'
use::std::{fs as q};
pub fn evil() { let _ = q::read("x"); }
RS
check fail "raw-string-before-split-tokens" <<'RS'
let r = r#"//"#; let _ = std ::
    fs::read(r);
RS

mkdir -p "$TMP/fail-file-name-with-space"
printf 'pub fn placeholder() {}\n' > "$TMP/fail-file-name-with-space/disk.rs"
printf 'use std::fs::File;\n' > "$TMP/fail-file-name-with-space/file with space.rs"
! sh "$GATE" "$TMP/fail-file-name-with-space" >/dev/null 2>&1 || { echo "FAIL (expected fail): file-name-with-space" >&2; exit 1; }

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

# --- Fail-closed checks: missing/invalid source directory ---

# Missing directory must fail.
! sh "$GATE" "$TMP/nonexistent-dir-xyz" >/dev/null 2>&1 || { echo "FAIL (expected fail): missing-directory" >&2; exit 1; }

# Existing but empty directory (no .rs files) must fail.
mkdir -p "$TMP/empty-dir"
! sh "$GATE" "$TMP/empty-dir" >/dev/null 2>&1 || { echo "FAIL (expected fail): empty-directory" >&2; exit 1; }

# Directory with .rs files but no disk.rs must fail.
mkdir -p "$TMP/no-disk-rs"
printf 'pub fn ok() {}\n' > "$TMP/no-disk-rs/lib.rs"
! sh "$GATE" "$TMP/no-disk-rs" >/dev/null 2>&1 || { echo "FAIL (expected fail): missing-disk-rs" >&2; exit 1; }

# Path that is a file, not a directory, must fail.
printf 'not a dir\n' > "$TMP/afile"
! sh "$GATE" "$TMP/afile" >/dev/null 2>&1 || { echo "FAIL (expected fail): path-is-file" >&2; exit 1; }

echo "OK: all scripts/check-disk-gate.sh tests passed."
