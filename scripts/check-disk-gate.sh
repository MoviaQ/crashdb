#!/bin/sh
# Fail-closed sprawdzenie, że kod silnika poza bramką dyskową (`disk.rs` i `disk/`)
# nie odwołuje się do systemu plików. Bez leksera Rusta: trafienie także w komentarzu
# lub stringu blokuje CI (świadomy wybór: brak fałszywych negatywów i zero zależności).

set -eu

SRC_DIR="${1:-crates/crashdb/src}"
PATTERN='(^|[^A-Za-z0-9_])((std|core|tokio|async_std|smol)::fs([^A-Za-z0-9_]|$)|fs::|File::(open|create|create_new|options)([^A-Za-z0-9_]|$)|OpenOptions([^A-Za-z0-9_]|$))|::fs::'

found=0

for file in $(find "$SRC_DIR" -type f -name '*.rs' | sort); do
    case "$file" in
        "$SRC_DIR/disk.rs"|"$SRC_DIR/disk/"*)
            continue
            ;;
    esac

    matches=$(grep -nE "$PATTERN" "$file" || true)
    # Łapie też wieloliniowe/grupowane `use [::]std::{ ... fs ... };`.
    grouped=$(awk '
        /(^|[^A-Za-z0-9_])use[[:space:]]+(::)?(std|core|tokio|async_std|smol)::\{/ { in_use = 1; start = NR }
        in_use {
            if ($0 ~ /(^|[^A-Za-z0-9_])fs([^A-Za-z0-9_]|$)/) {
                print start ": " $0
            }
            if ($0 ~ /;/) { in_use = 0 }
        }
    ' "$file")

    if [ -n "$matches" ] || [ -n "$grouped" ]; then
        echo "Naruszono bramkę dyskową w $file:" >&2
        [ -n "$matches" ] && echo "$matches" >&2
        [ -n "$grouped" ] && echo "$grouped" >&2
        found=1
    fi
done

if [ "$found" -ne 0 ]; then
    echo "Silnik może używać plików wyłącznie przez bramkę dyskową (disk.rs)." >&2
    exit 1
fi

echo "OK: brak użyć systemu plików poza bramką dyskową."
