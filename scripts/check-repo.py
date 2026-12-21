"""Sprawdza spójność repozytorium, której nie widzi kompilator."""

import re
import subprocess
import sys
import tomllib
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def tracked(pattern: str) -> list[Path]:
    """Pliki z gita, także nowe i jeszcze niedodane."""
    out = subprocess.run(
        ["git", "ls-files", "-z", "-co", "--exclude-standard", "--", pattern],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    return [ROOT / name for name in out.split("\0") if name and (ROOT / name).exists()]


def anchors(path: Path) -> set[str]:
    headings = re.findall(r"^#+ (.*)$", path.read_text(), re.M)
    return {re.sub(r"[^\w\- ]", "", h.lower()).replace(" ", "-") for h in headings}


def check_links() -> list[str]:
    errors = []
    for doc in tracked("*.md"):
        for link in re.findall(r"\]\(([^)\s]+)\)", doc.read_text()):
            if re.match(r"[a-z]+:", link):
                continue
            target, _, anchor = link.partition("#")
            path = (doc.parent / target).resolve() if target else doc
            if not path.exists():
                errors.append(f"{doc.relative_to(ROOT)}: link prowadzi donikąd: {link}")
            elif anchor and path.suffix == ".md" and anchor not in anchors(path):
                errors.append(f"{doc.relative_to(ROOT)}: brak nagłówka: {link}")
    return errors


def check_board() -> list[str]:
    """Każda karta ma dokładnie jedno miejsce na tablicy."""
    rows = re.findall(r"^\| (CD-\d+) \|", (ROOT / "KANBAN.md").read_text(), re.M)
    cards = re.findall(r"^## (CD-\d+)$", (ROOT / "docs/tasks.md").read_text(), re.M)
    errors = [f"KANBAN.md: {i} występuje {n} razy" for i, n in Counter(rows).items() if n > 1]
    errors += [f"docs/tasks.md: karta {i} powtórzona" for i, n in Counter(cards).items() if n > 1]
    errors += [f"KANBAN.md: brak zadania {i}, które ma kartę" for i in sorted(set(cards) - set(rows))]
    # CD-000 to zamknięty etap planowania, bez karty.
    errors += [f"docs/tasks.md: brak karty {i}" for i in sorted(set(rows) - set(cards) - {"CD-000"})]
    return errors


def check_crates() -> list[str]:
    """Pakiet bez wspólnych reguł omijałby cały clippy."""
    errors = []
    for manifest in tracked("*Cargo.toml"):
        data = tomllib.loads(manifest.read_text())
        if "package" in data and data.get("lints") != {"workspace": True}:
            errors.append(f"{manifest.relative_to(ROOT)}: brak `[lints] workspace = true`")
    return errors


def check_skipped_tests() -> list[str]:
    return [
        f"{src.relative_to(ROOT)}:{n}: wyłączony test (`#[ignore]`)"
        for src in tracked("*.rs")
        for n, line in enumerate(src.read_text().splitlines(), 1)
        if re.search(r"#\[.*\bignore\b", line)
    ]


def main() -> int:
    errors = check_links() + check_board() + check_crates() + check_skipped_tests()
    for error in errors:
        print(error, file=sys.stderr)
    print(f"Spójność repozytorium: {len(errors)} błędów")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
