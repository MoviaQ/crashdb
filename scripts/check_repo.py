import re
import subprocess
import sys
from collections import Counter
from pathlib import Path
from urllib.parse import unquote


def require_python_version(version_info: tuple[int, ...] = sys.version_info) -> None:
    if version_info < (3, 11):
        version = ".".join(str(part) for part in version_info[:3])
        raise SystemExit(
            f"scripts/check_repo.py requires Python 3.11+ (found {version})."
        )


require_python_version()

import tomllib

LINK = re.compile(r"""\]\(\s*(?:<([^>]*)>|([^)\s]+))(?:\s+["'(][^)]*)?\s*\)""")
IGNORE = re.compile(r"#\s*\[\s*(?:cfg_attr\s*\([^\]]*?,\s*)?ignore\s*[\]=,)]")
KANBAN_HEADINGS = (
    "Zasady przejmowania",
    "W toku",
    "Przegląd",
    "Gotowe",
    "Gotowe do wzięcia",
    "Backlog",
    "Wersja 2 (poza MVP)",
    "Dziennik",
)


def tracked(root: Path, pattern: str) -> list[Path]:
    out = subprocess.run(
        ["git", "ls-files", "-z", "-co", "--exclude-standard", "--", pattern],
        cwd=root, check=True, capture_output=True, text=True,
    ).stdout
    return [root / name for name in out.split("\0") if name and (root / name).exists()]


def prose(path: Path) -> str:
    lines = path.read_text().split("\n")

    result: list[str] = []
    i = 0
    while i < len(lines):
        line = lines[i]
        fence = re.match(r"^(`{3,}|~{3,})", line)
        if fence:
            char = fence.group(1)[0]
            min_len = len(fence.group(1))
            closer = re.compile(rf"^{re.escape(char)}{{{min_len},}}\s*$")
            i += 1
            while i < len(lines) and not closer.match(lines[i]):
                i += 1
            i += 1
            continue
        result.append(line)
        i += 1
    lines = result

    result = []
    in_code = False
    prev_blank = True
    for line in lines:
        indented = line.startswith("    ") or line.startswith("\t")
        blank = line.strip() == ""
        if in_code:
            if indented or blank:
                continue
            in_code = False
            result.append(line)
            prev_blank = False
        elif indented and prev_blank:
            in_code = True
        else:
            result.append(line)
            prev_blank = blank
    return "\n".join(result)


def anchors(path: Path) -> set[str]:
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
                errors.append(f"{doc.relative_to(root)}: link leads nowhere: {link}")
            elif anchor and path.suffix == ".md" and anchor not in anchors(path):
                errors.append(f"{doc.relative_to(root)}: missing heading: {link}")
    return errors


def check_board_headings(kanban_path: Path) -> list[str]:
    headings = re.findall(r"^## +(.*?)\s*$", prose(kanban_path), re.M)
    errors = [
        f"KANBAN.md: duplicate heading '## {name}' ({count} times)"
        for name, count in Counter(headings).items()
        if count > 1
    ]
    allowed = {name: index for index, name in enumerate(KANBAN_HEADINGS)}
    errors += [
        f"KANBAN.md: unknown heading '## {name}'"
        for name in headings
        if name not in allowed
    ]
    known_indices = [allowed[name] for name in headings if name in allowed]
    if known_indices != sorted(known_indices):
        errors.append("KANBAN.md: headings are not in canonical order")
    return errors


def check_board(root: Path) -> list[str]:
    kanban_path = root / "KANBAN.md"
    rows = re.findall(r"^\s*\|[^|\n]*?\b(CD-\d+)\b[^|\n]*\|", kanban_path.read_text(), re.M)
    cards = re.findall(r"^##\s+(CD-\d+)\b", (root / "docs/tasks.md").read_text(), re.M)
    errors = check_board_headings(kanban_path)
    errors += [f"KANBAN.md: {i} appears {n} times" for i, n in Counter(rows).items() if n > 1]
    errors += [f"docs/tasks.md: card {i} is repeated" for i, n in Counter(cards).items() if n > 1]
    errors += [f"KANBAN.md: missing task {i}, which has a card" for i in sorted(set(cards) - set(rows))]
    errors += [f"docs/tasks.md: missing card {i}" for i in sorted(set(rows) - set(cards) - {"CD-000"})]
    return errors


def check_crates(root: Path) -> list[str]:
    errors = []
    for manifest in tracked(root, "*Cargo.toml"):
        data = tomllib.loads(manifest.read_text())
        if "package" in data and data.get("lints") != {"workspace": True}:
            errors.append(f"{manifest.relative_to(root)}: missing `[lints] workspace = true`")
    return errors


def check_skipped_tests(root: Path) -> list[str]:
    errors = []
    for src in tracked(root, "*.rs"):
        text = src.read_text()
        for match in IGNORE.finditer(text):
            line = text.count("\n", 0, match.start()) + 1
            errors.append(f"{src.relative_to(root)}:{line}: disabled test (`#[ignore]`)")
    return errors


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    errors = check_links(root) + check_board(root) + check_crates(root) + check_skipped_tests(root)
    for error in errors:
        print(error, file=sys.stderr)
    print(f"Repository consistency: {len(errors)} errors")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
