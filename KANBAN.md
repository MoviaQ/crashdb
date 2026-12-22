# crashdb — tablica zadań

Aktualizacja: 2026-12-21. Źródło prawdy o statusie i właścicielu pracy.

Jak działa baza i co obiecuje: [dokument projektu](docs/PROJEKT.md).
Zakres i etapy: [plan](docs/PLAN.md). Powody wyborów: [decyzje](docs/decisions/).
Wymagania i odbiór: [karty zadań](docs/tasks.md).

## Zasady przejmowania

1. Przed edycją sprawdź `git status` i tę tablicę.
2. Weź zadanie z „Gotowe do wzięcia”: wpisz właściciela (`Claude Code`, `OpenCode`, `Maciej`) i przenieś do „W toku”. Zapisz to przed zmianami w kodzie.
3. Jedno zadanie ma jednego właściciela i kończy się jednym PR. Nie cofaj cudzych zmian.
4. Zmiana gwarancji albo formatu na dysku wymaga nowej decyzji zatwierdzonej przez Macieja. Nie zmieniaj ich po cichu w kodzie.
5. Przy ukończeniu wpisz dowód: komendę, wynik, commit. „Przegląd” oznacza, że autor skończył, ale odbiór jeszcze trwa.
6. Gdy zadanie trafia do „Gotowe”, przenieś z backlogu te, którym spełnił się warunek startu.

## W toku

Brak.

## Gotowe do wzięcia

| ID | Zadanie (1 PR) | Etap | Trudność | Właściciel |
|---|---|---|---|---|
| CD-009 | [Decyzja: format zapytań agenta i język nazw](docs/tasks.md#cd-009) | 3 | 🟢 Łatwe | Maciej + AI |
| CD-020 | [Decyzja: React czy czysty JavaScript](docs/tasks.md#cd-020) | 6 | 🟢 Łatwe | Maciej + AI |

Następne po przyjęciu CD-001: CD-002 i CD-004 (etap 1). Decyzje CD-009 i CD-020 mogą poczekać, aż będą potrzebne.

## Backlog

### Etap 1: udawany dysk i drzewo

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-003 | [Udawany dysk](docs/tasks.md#cd-003) | 🔴 Trudne | CD-002 |
| CD-005 | [Drzewo B+: zapis, odczyt, skan](docs/tasks.md#cd-005) | 🔴 Trudne | CD-004 |
| CD-006 | [Copy-on-write, checkpoint i ponowne otwarcie](docs/tasks.md#cd-006) | 🔴 Trudne | CD-003, CD-005 |
| CD-007 | [Usuwanie z drzewa](docs/tasks.md#cd-007) | 🟡 Średnie | CD-006 |

### Etap 2: pamięć podręczna

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-008 | [Cache stron](docs/tasks.md#cd-008) | 🟡 Średnie | CD-006 |

### Etap 3: dziennik i transakcje

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-010 | [Format dziennika i jego czytanie](docs/tasks.md#cd-010) | 🟡 Średnie | CD-003, CD-004 |
| CD-011 | [Transakcje: cel, warunek, limity, odtwarzanie](docs/tasks.md#cd-011) | 🔴 Trudne | CD-007, CD-008, CD-009, CD-010 |
| CD-012 | [Znacznik potwierdzenia i odmowa startu](docs/tasks.md#cd-012) | 🔴 Trudne | CD-011 |
| CD-013 | [Historia celów](docs/tasks.md#cd-013) | 🟡 Średnie | CD-011 |
| CD-014 | [Program w terminalu (CLI)](docs/tasks.md#cd-014) | 🟡 Średnie | CD-012, CD-013 |

### Etap 4: dowody

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-015 | [1000 scenariuszy awarii w CI](docs/tasks.md#cd-015) | 🔴 Trudne | CD-012, CD-013 |
| CD-016 | [Test samych testów](docs/tasks.md#cd-016) | 🟡 Średnie | CD-015 |
| CD-017 | [Ubijanie procesu na prawdziwym pliku](docs/tasks.md#cd-017) | 🟡 Średnie | CD-014 |

### Etap 5: szybkość

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-018 | [Benchmark z SQLite i LMDB](docs/tasks.md#cd-018) | 🟡 Średnie | CD-016 |
| CD-019 | [Zatwierdzanie grupowe i ponowny pomiar](docs/tasks.md#cd-019) | 🔴 Trudne | CD-018 |

### Etap 6: pokaz

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-021 | [Dziennik zdarzeń silnika](docs/tasks.md#cd-021) | 🟡 Średnie | CD-019 |
| CD-022 | [Odtwarzacz awarii na GitHub Pages](docs/tasks.md#cd-022) | 🔴 Trudne | CD-020, CD-021 |
| CD-023 | [README, demo jedną komendą i nagranie](docs/tasks.md#cd-023) | 🟡 Średnie | CD-017, CD-022 |

## Wersja 2 (poza MVP)

- Budżet odpowiedzi dla agenta ([decyzja 0004](docs/decisions/0004-cel-i-warunek-w-mvp.md)).
- Tryb podglądu z odnogami ([decyzja 0004](docs/decisions/0004-cel-i-warunek-w-mvp.md)).
- Wartości „przed → po” w historii ([decyzja 0006](docs/decisions/0006-historia-celow-w-bazie.md)).

## Przegląd

| ID | Zadanie | Właściciel | Dowód |
|---|---|---|---|
| CD-024 | [Ścisłe CI dla pracy agentów](docs/tasks.md#cd-024) | Claude Code | [PR nr 5](https://github.com/MoviaQ/crashdb/pull/5). `63a4beb`: pierwsza wersja, CI na GitHubie zielone (Ubuntu i macOS). `cc6b16b`: poprawki po niezależnym przeglądzie i dostosowanie kodu CD-004. Lokalnie na macOS: `scripts/check.sh`, `pokrycie` i `zizmor` OK, `mutanty` 21 (19 złapanych, 2 się nie kompilują). Logika `Strażnika` na atrapie GitHuba: 23 przypadki OK. Kod CD-004 po zmianach daje te same bajty co przed nimi (2000 zapisów, 8000 odczytów). Nie sprawdzono: `Strażnik` na GitHubie, bo ruszy dopiero po połączeniu z `main`. |
| CD-001 | [Szkielet projektu w Ruście i CI](docs/tasks.md#cd-001) | OpenCode | PR #2. Commity: `2db732d` (przejęcie), `0e5e385` (szkielet), `91b7ae7` (poprawki po przeglądzie). Workspace: `crates/crashdb` (biblioteka silnika) i `crates/crashdb-cli` (program); CI na Ubuntu i macOS; `AGENTS.md`. Sprawdzone na macOS: `cargo fmt --all --check` — OK; `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` — OK, 0 ostrzeżeń; `cargo test --workspace --all-features --locked` — 1/1 + 0 doctestów; celowo zepsuty test — `cargo test` kończy się kodem 101, po przywróceniu 1/1; `cargo run --quiet --locked -p crashdb-cli` — `crashdb 0.1.0`. CI GitHub Actions: zielone na Ubuntu i macOS. Nie sprawdzono lokalnie na Linuksie (sprawdza to CI). |
| CD-004 | [Format strony i superblocku](docs/tasks.md#cd-004) | Antigravity | Gałąź `cd-004-format-strony-i-superblocku`, commit `a254674`. Moduły `checksum` (CRC32C, bez zewnętrznych zależności) i `format` (strona 4096 B, superblock 4096 B, `select_superblock`, odmowa przy nieznanej wersji formatu). Sprawdzone na macOS: `cargo fmt --all --check` — OK; `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` — OK, 0 ostrzeżeń; `cargo test --workspace --all-features --locked` — 15/15 (3 unit testy `checksum`, 11 testów integracyjnych `format`, w tym zmiana każdego pojedynczego bitu w stronie i superblocku, 1 test CLI) + 0 doctestów. Nie sprawdzono: CI na Linuksie i macOS (brak push/PR), pełny fuzzing poza 200 losowymi buforami. |
| CD-002 | [Bramka dyskowa i prawdziwy plik](docs/tasks.md#cd-002) | Antigravity | PR #3 (draft), gałąź `cd-002-bramka-dyskowa` (po rebase na `c9cfea1`: `796aabc`..`f70ea91` + czyszczenie `FakeFile`). Cechy `Disk`/`DiskFile` (z `read_exact_at` i jawnym kontraktem krótkich odczytów w `read_at`), `RealFs`/`RealFile` (`F_FULLFSYNC` na macOS bez cichego przejścia na `fsync`, trwałe `create` z synchronizacją katalogu i sprzątaniem pliku przy błędzie `sync_dir`, walidacja nazw plików), fail-closed `scripts/check-disk-gate.sh` i `scripts/test-check-disk-gate.sh` w `scripts/check.sh`. Sprawdzone na macOS: `scripts/check.sh kod` — OK; `scripts/check.sh testy` (debug i release) — 11/11 unitów `crashdb` (w tym 8/8 `disk::tests`), 13/13 `format`, 1/1 `crashdb-cli`, 1/1 `cli`, 0 doctestów. Na CI (`f70ea91`): `Reguły`, `Testy` (Ubuntu i macOS) i pokrycie **96,04%** (`disk.rs` **94,62%**) — OK; `cargo mutants` (6 MISSED: 3 macOS-only + 3 `sync` → `Ok(())`; trwałość sprawdza CD-003/CD-017). Czeka na połączenie `ci/relax-agent-blockers` z `main` (`mutanty` diagnostyczne). Nie sprawdzono: `cargo-llvm-cov`/`cargo-mutants` lokalnie, trwałości po zaniku prądu i `F_FULLFSYNC` na różnych systemach plików macOS (CD-017). |

## Gotowe

| ID | Zadanie | Właściciel | Dowód |
|---|---|---|---|
| CD-000 | Etap 0: decyzje 0001–0011 i dokument projektu | Maciej + Claude Code | [docs/PROJEKT.md](docs/PROJEKT.md), [docs/decisions/](docs/decisions/). Tylko dokumentacja, kodu jeszcze nie ma. |

## Dziennik

- 2026-12-21: Maciej zatwierdził dokument projektu i decyzję 0011. Powstała tablica i karty CD-001–CD-023.
- 2026-12-21: CD-001 po niezależnym przeglądzie w „Przegląd” (PR #2, commity `2db732d`, `0e5e385`, `91b7ae7`); poprawiono podwójny run CI, dodano doctesty do `cargo test` i usunięto zbędny test wersji. CD-002 i CD-004 czekają w backlogu na przyjęcie CD-001.
