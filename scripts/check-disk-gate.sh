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

# Łapie też wiodące `::`, wieloliniowe i grupowane importy typu `use ::std::{io, fs as f};`.
GROUPED_USE_FS = re.compile(
    r"\buse\s+(?:::)?(?:std|core|tokio|async_std|smol)::\{[^;]*\bfs\b[^;]*;",
    re.DOTALL,
)

def _match_raw_string(text: str, i: int):
    """Jeśli na pozycji i zaczyna się raw string (r/br/cr + #* + "), zwraca (start_after_open, hashes)."""
    n = len(text)
    if i >= n:
        return None
    if i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"):
        return None
    if text[i] == "r":
        j = i + 1
    elif text[i] in ("b", "c") and i + 1 < n and text[i + 1] == "r":
        j = i + 2
    else:
        return None
    hashes = 0
    while j < n and text[j] == "#":
        hashes += 1
        j += 1
    if j < n and text[j] == '"':
        return j + 1, hashes
    return None

def _is_char_literal_end(text: str, i: int):
    """Jeśli na pozycji i zaczyna się literał znakowy `'...'`, zwraca indeks po zamykającym `'`.
    Lifetimes (`'a`, `'static`) zwracają None."""
    n = len(text)
    if i + 2 >= n or text[i] != "'":
        return None
    if text[i + 1] == "\\":
        j = i + 2
        while j < n and text[j] != "'" and text[j] != "\n":
            if text[j] == "\\" and j + 1 < n:
                j += 2
            else:
                j += 1
        if j < n and text[j] == "'":
            return j + 1
        return None
    if text[i + 2] == "'" and text[i + 1] != "\n":
        return i + 3
    return None

def strip_comments_and_literals(text: str) -> str:
    """Maskuje komentarze (//, /* ... */) i literały tekstowe/znakowe/raw stringi spacjami,
    zachowując dokładnie numery linii."""
    out = []
    i = 0
    n = len(text)

    def emit_spaces(start: int, end: int):
        for ch in text[start:end]:
            out.append("\n" if ch == "\n" else " ")

    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""

        # Komentarz liniowy // ...
        if ch == "/" and nxt == "/":
            j = i + 2
            while j < n and text[j] != "\n":
                j += 1
            emit_spaces(i, j)
            i = j
            continue

        # Zagnieżdżony komentarz blokowy /* ... */
        if ch == "/" and nxt == "*":
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if text[j] == "/" and j + 1 < n and text[j + 1] == "*":
                    depth += 1
                    j += 2
                elif text[j] == "*" and j + 1 < n and text[j + 1] == "/":
                    depth -= 1
                    j += 2
                else:
                    j += 1
            emit_spaces(i, j)
            i = j
            continue

        # Raw string: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw = _match_raw_string(text, i)
        if raw is not None:
            j, hashes = raw
            closing = '"' + "#" * hashes
            end_pos = text.find(closing, j)
            end = n if end_pos == -1 else end_pos + len(closing)
            emit_spaces(i, end)
            i = end
            continue

        # Zwykły string, byte string lub c-string: "...", b"...", c"..."
        if ch == '"' or (
            ch in ("b", "c")
            and nxt == '"'
            and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_"))
        ):
            j = i + (2 if ch in ("b", "c") else 1)
            while j < n:
                if text[j] == "\\" and j + 1 < n:
                    j += 2
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            emit_spaces(i, j)
            i = j
            continue

        # Literał znakowy lub bajtowy: 'a', '\'', '/' albo b'x' (pomija lifetime'y 'a).
        if ch == "'":
            end = _is_char_literal_end(text, i)
            if end is not None:
                emit_spaces(i, end)
                i = end
                continue
        elif (
            ch == "b"
            and nxt == "'"
            and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_"))
        ):
            end = _is_char_literal_end(text, i + 1)
            if end is not None:
                emit_spaces(i, end)
                i = end
                continue

        out.append(ch)
        i += 1

    return "".join(out)

found = False
for path in sorted(src_dir.rglob("*.rs")):
    rel = path.relative_to(src_dir).as_posix()
    if rel == "disk.rs" or rel.startswith("disk/"):
        continue

    raw_text = path.read_text(encoding="utf-8")
    cleaned = strip_comments_and_literals(raw_text)
    raw_lines = raw_text.splitlines()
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
