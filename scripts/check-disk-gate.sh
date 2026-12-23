#!/bin/sh

set -eu

SRC_DIR="${1:-crates/crashdb/src}"
while [ "$SRC_DIR" != "/" ] && [ "${SRC_DIR%/}" != "$SRC_DIR" ]; do
    SRC_DIR="${SRC_DIR%/}"
done
PATTERN='(^|[^A-Za-z0-9_])((std|core|tokio|async_std|smol)[[:space:]]*::[[:space:]]*fs([^A-Za-z0-9_]|$)|fs[[:space:]]*::|File[[:space:]]*::[[:space:]]*(open|create|create_new|options)([^A-Za-z0-9_]|$)|OpenOptions([^A-Za-z0-9_]|$))|::[[:space:]]*fs([^A-Za-z0-9_]|$)'
GROUPED_PATTERN='(^|[^A-Za-z0-9_])use([[:space:]]+|::[[:space:]]*)(::[[:space:]]*)?(std|core|tokio|async_std|smol)[[:space:]]*::[[:space:]]*\{[[:space:]]*([^;]*[^A-Za-z0-9_])?fs([^A-Za-z0-9_]|$)'

# Fail closed: the source directory must exist, be a directory, contain at
# least one .rs file, and the disk gate itself (disk.rs) must be present.
if [ ! -d "$SRC_DIR" ]; then
    echo "Disk gate: source directory '$SRC_DIR' does not exist or is not a directory." >&2
    exit 1
fi

files=$(mktemp)
trap 'rm -f "$files"' EXIT

if ! find "$SRC_DIR" -type f -name '*.rs' > "$files.unsorted"; then
    echo "Disk gate: failed to list .rs files in '$SRC_DIR'." >&2
    rm -f "$files.unsorted"
    exit 1
fi
sort "$files.unsorted" > "$files"
rm -f "$files.unsorted"

if [ ! -s "$files" ]; then
    echo "Disk gate: no .rs files found in '$SRC_DIR'." >&2
    exit 1
fi

if [ ! -f "$SRC_DIR/disk.rs" ]; then
    echo "Disk gate: disk.rs is missing from '$SRC_DIR'." >&2
    exit 1
fi

normalize() {
    awk '
    { buf = buf $0 "\n" }
    END {
        n = length(buf)
        out = ""
        i = 1
        while (i <= n) {
            c = substr(buf, i, 1)
            d = substr(buf, i + 1, 1)
            if (c == "/" && d == "/") {
                i += 2
                while (i <= n && substr(buf, i, 1) != "\n") i++
                out = out " "
                continue
            }
            if (c == "/" && d == "*") {
                depth = 1
                i += 2
                while (i <= n && depth > 0) {
                    a = substr(buf, i, 2)
                    if (a == "/*") { depth++; i += 2 }
                    else if (a == "*/") { depth--; i += 2 }
                    else i++
                }
                out = out " "
                continue
            }
            if (c == "r" && d == "#") {
                nx = substr(buf, i + 2, 1)
                if (nx ~ /[A-Za-z_]/) { i += 2; continue }
            }
            if (c == "r" || (c == "b" && d == "r") || (c == "c" && d == "r")) {
                prev = (i > 1) ? substr(buf, i - 1, 1) : ""
                if (prev !~ /[A-Za-z0-9_]/) {
                    j = i
                    if (c == "b" || c == "c") j++
                    k = j + 1
                    hashes = 0
                    while (substr(buf, k, 1) == "#") { hashes++; k++ }
                    if (substr(buf, k, 1) == "\"") {
                        k++
                        while (k <= n) {
                            if (substr(buf, k, 1) == "\"") {
                                m = k + 1
                                h = 0
                                while (h < hashes && substr(buf, m, 1) == "#") { h++; m++ }
                                if (h == hashes) { k = m; break }
                            }
                            k++
                        }
                        i = k
                        out = out " \"\""
                        continue
                    }
                }
            }
            if (c == "\"") {
                i++
                while (i <= n) {
                    a = substr(buf, i, 1)
                    if (a == "\\") { i += 2; continue }
                    i++
                    if (a == "\"") break
                }
                out = out " \"\""
                continue
            }
            if (c == "\047") {
                if (substr(buf, i + 1, 1) == "\\") {
                    k = i + 3
                    while (k <= n && k < i + 24 && substr(buf, k, 1) != "\047" && substr(buf, k, 1) != "\n") k++
                    if (substr(buf, k, 1) == "\047") { i = k + 1; out = out " \"\""; continue }
                } else if (substr(buf, i + 2, 1) == "\047") {
                    i += 3
                    out = out " \"\""
                    continue
                }
            }
            if (c == "\n" || c == "\t" || c == "\r") c = " "
            out = out c
            i++
        }
        print out
    }' "$1"
}

found=0
while IFS= read -r file; do
    case "$file" in
        "$SRC_DIR/disk.rs"|"$SRC_DIR/disk/"*)
            continue
            ;;
    esac

    matches=$(grep -nE "$PATTERN" "$file" || true)
    normalized=$(normalize "$file")
    collapsed=""
    if printf '%s\n' "$normalized" | grep -qE "$PATTERN|$GROUPED_PATTERN"; then
        collapsed="match after removing comments and collapsing whitespace"
    fi

    if [ -n "$matches" ] || [ -n "$collapsed" ]; then
        echo "Disk gate violated in $file:" >&2
        [ -n "$matches" ] && echo "$matches" >&2
        [ -n "$collapsed" ] && echo "$collapsed" >&2
        found=1
    fi
done < "$files"

if [ "$found" -ne 0 ]; then
    echo "The engine may use files only through the disk gate (disk.rs)." >&2
    exit 1
fi

echo "OK: no filesystem uses outside the disk gate."
