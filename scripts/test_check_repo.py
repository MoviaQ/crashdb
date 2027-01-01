import re
import subprocess
import tempfile
import unittest
from pathlib import Path

import check_repo


class CheckRepoTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)

    def write(self, name: str, text: str) -> None:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def test_links_accepted(self) -> None:
        self.write("target with space.md", "# Heading\n## [Link](x) and `code`\n# Heading\n")
        for link in [
            "<target with space.md>",
            "target%20with%20space.md#heading",
            '<target with space.md#heading-1> "title"',
            "<target with space.md#link-and-code>",
            "https://example.com/missing",
        ]:
            with self.subTest(link=link):
                self.write("a.md", f"[x]({link})\n")
                self.assertEqual([e for e in check_repo.check_links(self.root) if e.startswith("a.md")], [])

    def test_links_rejected(self) -> None:
        self.write("target.md", "# Present\n```sh\n# only code\n```\n")
        for link in ["missing.md", 'missing.md "title"', "<missing file.md>", "target.md#missing", "target.md#present-1", "target.md#only-code", "#missing"]:
            with self.subTest(link=link):
                self.write("a.md", f"[x]({link})\n")
                self.assertEqual(len(check_repo.check_links(self.root)), 1)

    def board(self, rows: str, cards: str) -> list[str]:
        self.write("KANBAN.md", rows)
        self.write("docs/tasks.md", cards)
        return check_repo.check_board(self.root)

    def test_board(self) -> None:
        cards = "## CD-001\n\n## CD-002\n"
        self.assertEqual(self.board("| CD-000 | x |\n| CD-001 | x |\n|**CD-002**| after CD-001 |\n", cards), [])
        self.assertEqual(
            self.board("| CD-001 | x |\n", cards),
            ["KANBAN.md: missing task CD-002, which has a card"],
        )
        self.assertEqual(
            self.board("| CD-001 | x |\n| CD-002 | x |\n  | [CD-002](y) | x |\n", cards),
            ["KANBAN.md: CD-002 appears 2 times"],
        )
        self.assertEqual(
            self.board("| CD-001 | x |\n| CD-002 | x |\n| CD-003 | x |\n", cards + "## CD-001 again\n"),
            ["docs/tasks.md: card CD-001 is repeated", "docs/tasks.md: missing card CD-003"],
        )

    def test_board_headings(self) -> None:
        cards = "## CD-001\n"
        canonical = "\n".join(
            [
                "## Zasady przejmowania",
                "## W toku",
                "## Przegląd",
                "| CD-001 | x |",
                "## Gotowe",
                "## Gotowe do wzięcia",
                "## Backlog",
                "### Etap 6",
                "## Wersja 2 (poza MVP)",
                "## Dziennik",
                "```md",
                "## Not a heading",
                "```",
            ]
        ) + "\n"
        self.assertEqual(self.board(canonical, cards), [])

        duplicate = canonical + "## Przegląd\n## Gotowe\n"
        dup_errors = self.board(duplicate, cards)
        self.assertIn("KANBAN.md: duplicate heading '## Przegląd' (2 times)", dup_errors)
        self.assertIn("KANBAN.md: duplicate heading '## Gotowe' (2 times)", dup_errors)

        unknown = canonical + "## Inne\n"
        self.assertEqual(
            self.board(unknown, cards),
            ["KANBAN.md: unknown heading '## Inne'"],
        )

        wrong_order = "\n".join(
            [
                "## Zasady przejmowania",
                "## W toku",
                "## Gotowe",
                "## Przegląd",
                "| CD-001 | x |",
                "## Gotowe do wzięcia",
                "## Backlog",
                "## Wersja 2 (poza MVP)",
                "## Dziennik",
            ]
        ) + "\n"
        self.assertEqual(
            self.board(wrong_order, cards),
            ["KANBAN.md: headings are not in canonical order"],
        )

    def test_crates(self) -> None:
        self.write("Cargo.toml", '[workspace]\nmembers = ["a"]\n')
        self.write("a/Cargo.toml", '[package]\nname = "a"\n[lints]\nworkspace = true\n')
        self.assertEqual(check_repo.check_crates(self.root), [])
        self.write("a/Cargo.toml", '[package]\nname = "a"\n')
        self.assertEqual(
            check_repo.check_crates(self.root),
            ["a/Cargo.toml: missing `[lints] workspace = true`"],
        )

    def test_prose_strips_fenced_code(self) -> None:
        self.write("a.md", "# Title\n```rust\n[link](missing.rs)\n```\n[ok](target.md)\n")
        self.write("target.md", "# Target\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual([e for e in errors if e.startswith("a.md")], [])

    def test_prose_strips_long_fences(self) -> None:
        self.write("a.md", "# Title\n````markdown\n[link](missing.md)\n````\n[ok](target.md)\n")
        self.write("target.md", "# Target\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual([e for e in errors if e.startswith("a.md")], [])

    def test_prose_strips_tilde_fences(self) -> None:
        self.write("a.md", "# Title\n~~~rust\n[link](missing.rs)\n~~~\n[ok](target.md)\n")
        self.write("target.md", "# Target\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual([e for e in errors if e.startswith("a.md")], [])

    def test_prose_strips_indented_code(self) -> None:
        self.write("a.md", "# Title\n\n    [link](missing.rs)\n\n[ok](target.md)\n")
        self.write("target.md", "# Target\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual([e for e in errors if e.startswith("a.md")], [])

    def test_prose_keeps_links_after_code(self) -> None:
        self.write("a.md", "```rust\ncode\n```\n\n    indented\n\n[real](missing.md)\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual(len([e for e in errors if e.startswith("a.md")]), 1)

    def test_prose_keeps_list_item_continuation(self) -> None:
        self.write("a.md", "- item\n    [link](missing.md)\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual(len([e for e in errors if e.startswith("a.md")]), 1)

    def test_prose_keeps_paragraph_continuation(self) -> None:
        self.write("a.md", "Some paragraph\n    with [link](missing.md)\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual(len([e for e in errors if e.startswith("a.md")]), 1)

    def test_prose_closer_longer_than_opener(self) -> None:
        self.write("a.md", "```\ncode\n````\n[real](missing.md)\n")
        errors = check_repo.check_links(self.root)
        self.assertEqual(len([e for e in errors if e.startswith("a.md")]), 1)

    def test_skipped_tests(self) -> None:
        for attr in ["#[ignore]", '#[ignore = "slow"]', "#[\n    ignore\n]", "#[cfg_attr(unix, ignore)]", "#[test] #[ignore]"]:
            with self.subTest(attr=attr):
                self.write("a.rs", f"\n{attr}\nfn a() {{}}\n")
                self.assertEqual(
                    check_repo.check_skipped_tests(self.root),
                    ["a.rs:2: disabled test (`#[ignore]`)"],
                )
        self.write("a.rs", '#[expect(dead_code, reason = "ignore")]\nfn ignore() {}\n')
        self.assertEqual(check_repo.check_skipped_tests(self.root), [])

    def test_require_python_version(self) -> None:
        with self.assertRaises(SystemExit) as ctx:
            check_repo.require_python_version((3, 9, 6))
        self.assertIn("Python 3.11+", str(ctx.exception))
        self.assertIn("3.9.6", str(ctx.exception))
        check_repo.require_python_version((3, 11, 0))
        check_repo.require_python_version((3, 13, 0))

    def test_macos_filter_table(self) -> None:
        workflow = (Path(__file__).resolve().parent.parent / ".github/workflows/ci.yml").read_text()
        match = re.search(r"grep -Eq '([^']+)'", workflow)
        self.assertIsNotNone(match, "macOS filter regex not found in .github/workflows/ci.yml")
        pattern = match.group(1)

        cases = [
            ("crates/crashdb/src/disk.rs", True),
            ("crates/crashdb/src/disk/real.rs", True),
            ("crates/crashdb/src/checksum.rs", True),
            ("crates/crashdb/tests/store.rs", True),
            ("crates/crashdb-cli/src/main.rs", True),
            ("crates/crashdb-bench/src/engine.rs", True),
            ("crates/crashdb-bench/src/cli.rs", True),
            ("scripts/check.sh", True),
            ("scripts/check-disk-gate.sh", True),
            ("scripts/check_repo.py", True),
            ("Cargo.toml", True),
            ("crates/crashdb/Cargo.toml", True),
            ("Cargo.lock", True),
            ("rust-toolchain.toml", True),
            (".github/workflows/ci.yml", True),
            ("README.md", False),
            ("KANBAN.md", False),
            ("docs/PROJEKT.md", False),
            ("crates/crashdb/src/tree.rs", False),
            ("crates/crashdb/src/checksum_other.rs", False),
            ("crates/crashdb/src/disk_other.rs", False),
            ("scripts_other/foo.sh", False),
        ]
        for path, expected in cases:
            with self.subTest(path=path):
                result = subprocess.run(
                    ["grep", "-Eq", pattern],
                    input=f"{path}\n",
                    text=True,
                )
                self.assertEqual(result.returncode == 0, expected)


if __name__ == "__main__":
    unittest.main()
