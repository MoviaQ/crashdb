"""Sprawdza spójność repozytorium, której nie widzi kompilator."""

import re
import subprocess
import sys
import tomllib
from collections import Counter
from pathlib import Path
from urllib.parse import unquote

LINK = re.compile(r"""\]\(\s*(?:<([^>]*)>|([^)\s]+))(?:\s+["'(][^)]*)?\s*\)""")
IGNORE = re.compile(r"#\s*\[\s*(?:cfg_attr\s*\([^\]]*?,\s*)?ignore\s*[\]=,)]")


def tracked(root: Path, pattern: str) -> list[Path]:
    """Pliki z gita, także nowe i jeszcze niedodane."""
    out = subprocess.run(
        ["git", "ls-files", "-z", "-co", "--exclude-standard", "--", pattern],
        cwd=root, check=True, capture_output=True, text=True,
    ).stdout
    return [root / name for name in out.split("\0") if name and (root / name).exists()]


def prose(path: Path) -> str:
    """Markdown bez bloków kodu."""
    return re.sub(r"^(```|~~~).*?^\1", "", path.read_text(), flags=re.M | re.S)


def anchors(path: Path) -> set[str]:
    """Kotwice nagłówków tak, jak tworzy je GitHub."""
    seen: Counter[str] = Counter()
    result = set()
    for heading in re.findall(r"^#+ +(.*?)\s*$", prose(path), re.M):
        text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading)
        slug = re.sub(r"[^\w\- ]", "", text.lower()).replace(" ", "-")
        result.add(f"{slug}-{seen[slug]}" if seen[slug] else slug)
        seen[slug] += 1
    return result


def check_links(root: Path) -> list[str]:
    errors = []
    for doc in tracked(root, "*.md"):
        for match in LINK.finditer(prose(doc)):
            link = match[1] or match[2]
            if re.match(r"[a-z]+:", link):
                continue
            target, _, anchor = unquote(link).partition("#")
            path = (doc.parent / target).resolve() if target else doc
            if not path.exists():
                errors.append(f"{doc.relative_to(root)}: link prowadzi donikąd: {link}")
            elif anchor and path.suffix == ".md" and anchor not in anchors(path):
                errors.append(f"{doc.relative_to(root)}: brak nagłówka: {link}")
    return errors


def check_board(root: Path) -> list[str]:
    """Każda karta ma dokładnie jedno miejsce na tablicy."""
    rows = re.findall(r"^\s*\|[^|\n]*?\b(CD-\d+)\b[^|\n]*\|", (root / "KANBAN.md").read_text(), re.M)
    cards = re.findall(r"^##\s+(CD-\d+)\b", (root / "docs/tasks.md").read_text(), re.M)
    errors = [f"KANBAN.md: {i} występuje {n} razy" for i, n in Counter(rows).items() if n > 1]
    errors += [f"docs/tasks.md: karta {i} powtórzona" for i, n in Counter(cards).items() if n > 1]
    errors += [f"KANBAN.md: brak zadania {i}, które ma kartę" for i in sorted(set(cards) - set(rows))]
    # CD-000 to zamknięty etap planowania, bez karty.
    errors += [f"docs/tasks.md: brak karty {i}" for i in sorted(set(rows) - set(cards) - {"CD-000"})]
    return errors


def check_crates(root: Path) -> list[str]:
    """Pakiet bez wspólnych reguł omijałby cały clippy."""
    errors = []
    for manifest in tracked(root, "*Cargo.toml"):
        data = tomllib.loads(manifest.read_text())
        if "package" in data and data.get("lints") != {"workspace": True}:
            errors.append(f"{manifest.relative_to(root)}: brak `[lints] workspace = true`")
    return errors


def check_skipped_tests(root: Path) -> list[str]:
    errors = []
    for src in tracked(root, "*.rs"):
        text = src.read_text()
        for match in IGNORE.finditer(text):
            line = text.count("\n", 0, match.start()) + 1
            errors.append(f"{src.relative_to(root)}:{line}: wyłączony test (`#[ignore]`)")
    return errors


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    errors = check_links(root) + check_board(root) + check_crates(root) + check_skipped_tests(root)
    for error in errors:
        print(error, file=sys.stderr)
    print(f"Spójność repozytorium: {len(errors)} błędów")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
