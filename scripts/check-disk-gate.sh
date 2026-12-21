#!/bin/sh
# Sprawdza, że kod silnika poza bramką dyskową (`crates/crashdb/src/disk.rs`)
# nie sięga bezpośrednio po system plików (`std::fs` ani podobne).

set -eu

SRC_DIR="crates/crashdb/src"
PATTERN='(std::fs|::fs::|tokio::fs|async_std::fs|smol::fs|\bFile::(open|create)\b|\bOpenOptions\b)'

found=0

for file in $(find "$SRC_DIR" -type f -name '*.rs' | sort); do
    case "$file" in
        "$SRC_DIR/disk.rs"|"$SRC_DIR/disk/"*)
            continue
            ;;
    esac

    # Pomijamy linie będące wyłącznie komentarzami (// ...).
    matches=$(grep -nE "$PATTERN" "$file" | grep -vE '^[0-9]+:[[:space:]]*//' || true)
    if [ -n "$matches" ]; then
        echo "Naruszono bramkę dyskową w $file:" >&2
        echo "$matches" >&2
        found=1
    fi
done

if [ "$found" -ne 0 ]; then
    echo "Silnik może używać plików wyłącznie przez crates/crashdb/src/disk.rs." >&2
    exit 1
fi

echo "OK: brak użyć systemu plików poza bramką dyskową."
