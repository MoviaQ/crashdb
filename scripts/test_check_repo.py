"""Testy `check_repo.py` na małych, tymczasowych repozytoriach."""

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
        self.write("cel z odstępem.md", "# Nagłówek\n## [Link](x) i `kod`\n# Nagłówek\n")
        for link in [
            "<cel z odstępem.md>",
            "cel%20z%20odstępem.md#nagłówek",
            '<cel z odstępem.md#nagłówek-1> "tytuł"',
            "<cel z odstępem.md#link-i-kod>",
            "https://example.com/brak",
        ]:
            with self.subTest(link=link):
                self.write("a.md", f"[x]({link})\n")
                self.assertEqual([e for e in check_repo.check_links(self.root) if e.startswith("a.md")], [])

    def test_links_rejected(self) -> None:
        self.write("cel.md", "# Jest\n```sh\n# tylko kod\n```\n")
        for link in ["brak.md", 'brak.md "tytuł"', "<brak pliku.md>", "cel.md#brak", "cel.md#jest-1", "cel.md#tylko-kod", "#brak"]:
            with self.subTest(link=link):
                self.write("a.md", f"[x]({link})\n")
                self.assertEqual(len(check_repo.check_links(self.root)), 1)

    def board(self, rows: str, cards: str) -> list[str]:
        self.write("KANBAN.md", rows)
        self.write("docs/tasks.md", cards)
        return check_repo.check_board(self.root)

    def test_board(self) -> None:
        cards = "## CD-001\n\n## CD-002\n"
        self.assertEqual(self.board("| CD-000 | x |\n| CD-001 | x |\n|**CD-002**| po CD-001 |\n", cards), [])
        self.assertEqual(self.board("| CD-001 | x |\n", cards), ["KANBAN.md: brak zadania CD-002, które ma kartę"])
        self.assertEqual(
            self.board("| CD-001 | x |\n| CD-002 | x |\n  | [CD-002](y) | x |\n", cards),
            ["KANBAN.md: CD-002 występuje 2 razy"],
        )
        self.assertEqual(
            self.board("| CD-001 | x |\n| CD-002 | x |\n| CD-003 | x |\n", cards + "## CD-001 znowu\n"),
            ["docs/tasks.md: karta CD-001 powtórzona", "docs/tasks.md: brak karty CD-003"],
        )

    def test_crates(self) -> None:
        self.write("Cargo.toml", '[workspace]\nmembers = ["a"]\n')
        self.write("a/Cargo.toml", '[package]\nname = "a"\n[lints]\nworkspace = true\n')
        self.assertEqual(check_repo.check_crates(self.root), [])
        self.write("a/Cargo.toml", '[package]\nname = "a"\n')
        self.assertEqual(check_repo.check_crates(self.root), ["a/Cargo.toml: brak `[lints] workspace = true`"])

    def test_skipped_tests(self) -> None:
        for attr in ["#[ignore]", '#[ignore = "wolny"]', "#[\n    ignore\n]", "#[cfg_attr(unix, ignore)]", "#[test] #[ignore]"]:
            with self.subTest(attr=attr):
                self.write("a.rs", f"\n{attr}\nfn a() {{}}\n")
                self.assertEqual(check_repo.check_skipped_tests(self.root), ["a.rs:2: wyłączony test (`#[ignore]`)"])
        self.write("a.rs", '#[expect(dead_code, reason = "ignore")]\nfn ignore() {}\n')
        self.assertEqual(check_repo.check_skipped_tests(self.root), [])


if __name__ == "__main__":
    unittest.main()
