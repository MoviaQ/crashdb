#!/bin/sh
# Sprawdza, że kod silnika poza bramką dyskową (`disk.rs` i `disk/`)
# nie sięga bezpośrednio po system plików (`std::fs` ani podobne).
# Opcjonalny pierwszy argument wskazuje katalog źródłowy (domyślnie crates/crashdb/src).

set -eu

SRC_DIR="${1:-crates/crashdb/src}"

python3 - "$SRC_DIR" <<'PY'
import pathlib
import re
import sys

src_dir = pathlib.Path(sys.argv[1])
if not src_dir.is_dir():
    print(f"Katalog nie istnieje: {src_dir}", file=sys.stderr)
    sys.exit(2)

SINGLE_LINE_PATTERNS = [
    ("bezpośredni import/wywołanie fs", re.compile(r"\b(?:std|core|tokio|async_std|smol)::fs\b")),
    ("odwołanie ::fs::", re.compile(r"::fs::")),
    ("odwołanie fs::", re.compile(r"(?<![A-Za-z0-9_])fs::")),
    ("wywołanie File::open/create/create_new/options", re.compile(r"\bFile::(?:open|create|create_new|options)\b")),
    ("użycie OpenOptions", re.compile(r"\bOpenOptions\b")),
]

# Łapie też wieloliniowe i grupowane importy typu `use std::{io, fs as f};`.
GROUPED_USE_FS = re.compile(
    r"\buse\s+(?:std|core|tokio|async_std|smol)::\{[^;]*\bfs\b[^;]*;",
    re.DOTALL,
)

def strip_comments(text: str) -> str:
    """Usuwa komentarze // oraz /* ... */, zachowując numery linii."""
    out = []
    i = 0
    n = len(text)
    in_line = False
    block_depth = 0
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if in_line:
            if ch == "\n":
                in_line = False
                out.append("\n")
            else:
                out.append(" ")
            i += 1
        elif block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                out.append("  ")
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                out.append("  ")
                i += 2
            elif ch == "\n":
                out.append("\n")
                i += 1
            else:
                out.append(" ")
                i += 1
        else:
            if ch == "/" and nxt == "/":
                in_line = True
                out.append("  ")
                i += 2
            elif ch == "/" and nxt == "*":
                block_depth = 1
                out.append("  ")
                i += 2
            else:
                out.append(ch)
                i += 1
    return "".join(out)

found = False
for path in sorted(src_dir.rglob("*.rs")):
    rel = path.relative_to(src_dir).as_posix()
    if rel == "disk.rs" or rel.startswith("disk/"):
        continue

    cleaned = strip_comments(path.read_text(encoding="utf-8"))
    raw_lines = path.read_text(encoding="utf-8").splitlines()
    file_violations = []

    for lineno, line in enumerate(cleaned.splitlines(), start=1):
        for label, pattern in SINGLE_LINE_PATTERNS:
            if pattern.search(line):
                file_violations.append((lineno, label, raw_lines[lineno - 1]))
                break

    for match in GROUPED_USE_FS.finditer(cleaned):
        lineno = cleaned.count("\n", 0, match.start()) + 1
        if not any(existing_line == lineno for existing_line, _, _ in file_violations):
            file_violations.append((lineno, "grupowany import fs", raw_lines[lineno - 1]))

    if file_violations:
        found = True
        print(f"Naruszono bramkę dyskową w {path}:", file=sys.stderr)
        for lineno, label, raw in sorted(file_violations):
            print(f"  {lineno}: [{label}] {raw}", file=sys.stderr)

if found:
    print("Silnik może używać plików wyłącznie przez bramkę dyskową (disk.rs).", file=sys.stderr)
    sys.exit(1)

print("OK: brak użyć systemu plików poza bramką dyskową.")
PY
