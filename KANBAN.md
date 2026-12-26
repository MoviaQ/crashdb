# crashdb — tablica zadań

Aktualizacja: 2026-12-23. Źródło prawdy o statusie i właścicielu pracy.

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

## Przegląd

| ID | Zadanie | Właściciel | Dowód |
|---|---|---|---|
| CD-033 | [Poprawność protokołu CLI i testy](docs/tasks.md#cd-033) ([#44](https://github.com/MoviaQ/crashdb/issues/44), [#45](https://github.com/MoviaQ/crashdb/issues/45), [#46](https://github.com/MoviaQ/crashdb/issues/46), [#47](https://github.com/MoviaQ/crashdb/issues/47), [#50](https://github.com/MoviaQ/crashdb/issues/50), [#55](https://github.com/MoviaQ/crashdb/issues/55)) | OpenCode | [PR #65](https://github.com/MoviaQ/crashdb/pull/65), gałąź `cd-033-cli-protocol`, kod `b53aaa8` + poprawki po recenzji `63726e5`, `4c4b066`. `scan` pomija wpisy z nie-UTF-8 kluczem/wartością i zwraca `skipped` (decyzja 0012 z dopiskiem zatwierdzonym przez Macieja 2026-12-25); kontrakt kodów wyjścia 0/1 (także zamknięty potok = 0), `args_os` bez paniki, O(1) ISO-8601; `if_absent: false` i puste `changes` odrzucane, duplikaty kluczy JSON przez `serde` (także escapy i pary surogatów), `condition_failed` zachowuje pola z `{"not_text": true}` dla binarnych wartości; `mark_problem` w JSON oraz ostrzeżenie w `check`/`settings` (także przy błędzie), `settings` waliduje flagi przed otwarciem bazy; `HistoryError::InvalidUtf8` -> `not_text`; testy w `src/tests.rs` i `tests/cli.rs` (16 + 20 + 2). Naprawa błędu kompilacji z `main` w `crates/crashdb/tests/crash_scenarios/trace.rs` (brak `check_sync`). Lokalnie na macOS: `scripts/check.sh code` OK, `scripts/check.sh tests` OK (debug, crash_scenarios, release). `peer-pr-review` (OpenCode `t7s`, rundy 1–3/3): PASS na `4c4b066`; runda bezpieczeństwa (subagent `deepseek-v4.1-flash`): 1 defekt (`settings` otwierało bazę przed walidacją flag, ostrzeżenie mark ginęło przy błędzie) poprawiony w `4c4b066`. Nie sprawdzono: `coverage`, `mutants`, Linux lokalnie, CI. |
| CD-031 | [Poprawność bazy, mark i dysku](docs/tasks.md#cd-031) ([#38](https://github.com/MoviaQ/crashdb/issues/38), [#39](https://github.com/MoviaQ/crashdb/issues/39), [#40](https://github.com/MoviaQ/crashdb/issues/40), [#41](https://github.com/MoviaQ/crashdb/issues/41)) | Antigravity | [PR #63](https://github.com/MoviaQ/crashdb/pull/63), gałąź `cd-031-core-correctness`, kod `0d5dea9` + poprawki po przeglądzie `03654ba`. Atomowy `apply_committed` (batch przed mutacją), aktualizacja `last_tx`/`last_lsn`/`journal_len` przed `mark.advance`, wczesne sprawdzanie błędu syncu mark (`DiskFile::check_sync`, `ReadOnly` przed zapisem dziennika), `Flusher::check` zsynchronizowany z `syncing`, jednokrotna ponowna próba w `Flusher::drop` po błędzie, testy wszystkich kombinacji slotów `Mark::load`, `history_len = 0` i czyszczenie historii poza oknem przy zmianie ustawień + atomowy `checkpoint_with_settings` i warunkowe przywracanie historii tylko sprzed commita store, usunięcie `sync_dir` z `RealFs::open`. Lokalnie na macOS: `scripts/check.sh` OK na `0d5dea9`, po rundzie 1 (`03654ba`): `fmt`, `clippy -D warnings`, `disk::tests` 18/18, `db` 23/23, `history` 16/16, `mark` 15/15, `lib` 89/89 OK. `peer-pr-review` (OpenCode `t6w`, rundy 1–2/3): PASS na `03654ba`. Nie sprawdzono: `coverage`, `mutants`, Linux, CI (limit rozliczeń GitHub Actions). |
| CD-032 | [Weryfikacja drzewa/store i koszt checkpointu](docs/tasks.md#cd-032) ([#42](https://github.com/MoviaQ/crashdb/issues/42), [#43](https://github.com/MoviaQ/crashdb/issues/43)) | OpenCode | [PR #62](https://github.com/MoviaQ/crashdb/pull/62), początek kodu `d65ca55`, poprawka po przeglądzie `44b89c4`. `Tree::check` czyta każdą osiągalną stronę z dysku (bez cache) i sprawdza generację wobec superblocku; `Node::count_while` obsługuje pusty klucz wpisu 0 strony wewnętrznej dla `is_lt`; `build`/`encoded_size` odrzucają niestale rosnące klucze; `Store::checkpoint` przekazuje leniwy iterator wolnych stron i bez zmian nie skanuje zakresu slotów. Testy regresyjne: uszkodzenie strony w cache, generacja nowsza niż superblock, pusty klucz, nieposortowane wpisy (także z wspólnym prefiksem i duplikaty), `rebuild_in_range` z zakresem `u64::MAX`; w teście awarii checkpointu `contents` pomijane po symulowanej utracie zasilania (dysk jest wtedy martwy). Lokalnie na macOS: `scripts/check.sh` — kod OK (fmt, clippy, doc, `check_repo.py`, bramki dyskowe) i testy debug/release OK; `peer-pr-review` (OpenCode, rundy 1–2): PASS na `44b89c4`. Nie sprawdzono: Linux, CI (w toku), `scripts/check.sh coverage`, `scripts/check.sh mutants`. |

## Gotowe

| ID | Zadanie | Właściciel | Dowód |
|---|---|---|---|
| CD-035 | [Uszczelnienie skryptów i CI](docs/tasks.md#cd-035) ([#51](https://github.com/MoviaQ/crashdb/issues/51), [#52](https://github.com/MoviaQ/crashdb/issues/52), [#53](https://github.com/MoviaQ/crashdb/issues/53)) | Mistral Vibe | [PR #61](https://github.com/MoviaQ/crashdb/pull/61) (połączony `d1884e0`, 2026-12-23). `check-disk-gate.sh` fail-closed (missing/empty dir, no .rs, missing disk.rs), separacja find/sort, testy negatywne. Filtr macOS w CI rozszerzony o `crates/**/tests/.*` i `crates/crashdb-cli/src/.*`, `set -euo pipefail` w kroku decyzyjnym. Fix wycieku mktemp w `check.sh` (RETURN→EXIT trap), poprawiony parser `prose()` w `check_repo.py` (indented code po pustej linii, dłuższe fence'e), 13 testów jednostkowych. Doprecyzowano zakres reguły w AGENTS.md. `peer-pr-review` (OpenCode, rundy 1–2): PASS na `d23ec19`. Lokalnie: `scripts/check.sh code` OK, testy skryptów OK. Nie sprawdzono: pełne `scripts/check.sh` (flaky test kill z CD-036), CI. |

## Gotowe do wzięcia

| ID | Zadanie (1 PR) | Etap | Trudność | Właściciel |
|---|---|---|---|---|
| CD-020 | [Decyzja: React czy czysty JavaScript](docs/tasks.md#cd-020) | 6 | 🟢 Łatwe | Maciej + AI |

Następne w kolejce: CD-020 (CD-015 w przeglądzie).

## Backlog

### Etap 3: dziennik i transakcje

*(pusty)*

### Etap 4: dowody

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-016 | [Test samych testów](docs/tasks.md#cd-016) | 🟡 Średnie | CD-015 |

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

### Poprawki po przeglądzie 2026-12-23

| ID | Zadanie (1 PR) | Trudność | Warunek startu |
|---|---|---|---|
| CD-034 | [Wejście i użycie CLI](docs/tasks.md#cd-034) ([#48](https://github.com/MoviaQ/crashdb/issues/48), [#49](https://github.com/MoviaQ/crashdb/issues/49)) | 🟢 Łatwe | CD-033 |
| CD-036 | [Wzmocnienie testów](docs/tasks.md#cd-036) ([#54](https://github.com/MoviaQ/crashdb/issues/54), [#56](https://github.com/MoviaQ/crashdb/issues/56)) | 🟡 Średnie | CD-031, CD-032 |
| CD-037 | [Wydajność zapytań historii](docs/tasks.md#cd-037) ([#57](https://github.com/MoviaQ/crashdb/issues/57)) | 🟡 Średnie | CD-031 (zmiana formatu wymaga decyzji Macieja) |
| CD-038 | [Ergonomia API biblioteki](docs/tasks.md#cd-038) ([#58](https://github.com/MoviaQ/crashdb/issues/58)) | 🟡 Średnie | CD-031 |
| CD-039 | [Status README i szybki start CLI](docs/tasks.md#cd-039) ([#59](https://github.com/MoviaQ/crashdb/issues/59)) | 🟢 Łatwe | CD-033 |

## Błędy z przeglądu 2026-12-26 (jeszcze bez kart)

CLI na `main` po [PR #65](https://github.com/MoviaQ/crashdb/pull/65) (CD-033, OpenCode):

- Odmowa (`"ok": false`) kończy się kodem 0, gdy odbiorca zamknie potok. Odtworzone: normalnie 1, z `| true` 0. Decyzja 0012 opisuje to sprzecznie.
- `scan` czasem pokazuje binarny nagłówek historii `_history/<tx>/0000` jako tekst, zależnie od godziny zapisu; pominięte nagłówki zawyżają `skipped`. Odtworzone: 20 zapisów z celem, 12 nagłówków widocznych, `skipped` = 8.
- PR scalono przy czerwonym `CI OK` i `Test quality` (`gh pr checks 65`); przegląd zgłosił 5 mutantów `MISSED`.
- Z przeglądu, nie sprawdzone osobno: ostrzeżenie o braku `data.mark` może zginąć po nieudanym checkpoincie; decyzja 0012 obiecuje `not_text` dla `history`; powtórzony klucz JSON jest opisany jako „Bad JSON”.

[PR #66](https://github.com/MoviaQ/crashdb/pull/66) (CD-016, Mistral Vibe), do poprawy przed scaleniem:

- `check.sh` wszędzie używa `--all-features`, więc domyślna wersja silnika (bez `test-breakage`) nie jest kompilowana ani testowana w CI.
- Zdublowane gałęzie `cfg` i trzy kopie `omit_checksum`; prościej, gdy `breakage::armed()` istnieje zawsze i bez tej opcji zwraca `false`.
- Wyjątki w `.cargo/mutants.toml` wskazują numery linii i pękną po edycji.
- Globalny przełącznik usterek wymaga blokady w każdym teście scenariuszy.

Porządek: issues #44–#47, #50 i #55 są nadal otwarte mimo scalonego PR #65; przed zamknięciem sprawdzić każde.

## Wersja 2 (poza MVP)

- Dane binarne w JSON, np. `value_base64` ([decyzja 0012](docs/decisions/0012-agent-request-format.md)).
- Budżet odpowiedzi dla agenta ([decyzja 0004](docs/decisions/0004-goal-and-condition-in-mvp.md)).
- Tryb podglądu z odnogami ([decyzja 0004](docs/decisions/0004-goal-and-condition-in-mvp.md)).
- Wartości „przed → po” w historii ([decyzja 0006](docs/decisions/0006-goal-history-in-the-database.md)).

## Przegląd

| ID | Zadanie | Właściciel | Dowód |
|---|---|---|---|
| CD-015 | [1000 scenariuszy awarii w CI](docs/tasks.md#cd-015) | Antigravity | [PR #37](https://github.com/MoviaQ/crashdb/pull/37), gałąź `cd-015-crash-scenarios`, pierwotny commit `8180818` (poprawki po rundzie 1 recenzji: rozbicie na moduły `crates/crashdb/tests/crash_scenarios/`, usunięcie duplikatu formatu znacznika, widoczny raport w `scripts/check.sh`; plus poprawka `crates/crashdb-cli/tests/kill.rs` w `eed5100`: rozgrzewka pomiaru czasu zapisu i filtr `key.starts_with(prefix)` w `scan_prefix`). `cargo test -p crashdb --test crash_scenarios --locked -- --nocapture`: 8 passed; `crash report: 1000 scenarios (seeds 0..=999), 475 multi-crash startups, 38 mark warnings, 0 errors` (po 100 na każdy z 10 momentów z sekcji 8 `docs/PROJEKT.md`); `corruption report: 200 scenarios (seeds 0..=199), 106 refused, 94 started intact, 40 mark warnings, 0 silent corruptions`. Lokalnie stres-test `CRASHDB_SCENARIOS=5000 CRASHDB_CORRUPTION_SCENARIOS=1000`: 0 błędów. Lokalnie na macOS: `scripts/check.sh` OK i 5 powtórzeń `kill` w `--release` OK. Powtarzanie ziarna: `CRASHDB_SEED=<seed> cargo test -p crashdb --test crash_scenarios random_crash_scenarios -- --nocapture`. Nie sprawdzono: trwałość po prawdziwym zaniku prądu (symulacja + `kill -9`). |

## Gotowe

| ID | Zadanie | Właściciel | Dowód |
|---|---|---|---|
| CD-017 | [Ubijanie procesu na prawdziwym pliku](docs/tasks.md#cd-017) | Mistral Vibe | [PR #36](https://github.com/MoviaQ/crashdb/pull/36) (połączony `842497f`, 2026-12-23), gałąź `cd-017-kill`, head `f242537`. Testy w `crates/crashdb-cli/tests/kill.rs`: `kill_during_write_never_leaves_partial_state` i `confirmed_transactions_survive_kills`. Lokalnie na macOS: `scripts/check.sh` OK. Nie sprawdzono: Linux, pokrycie, mutanty; CI na `main` nie wystartowało z powodu limitu rozliczeń GitHub Actions. Test nie sprawdza zaniku zasilania — tylko zakończenie procesu. Uwagi do słabych asercji i wrażliwości czasowej testów: [#54](https://github.com/MoviaQ/crashdb/issues/54). |
| CD-014 | [Program w terminalu (CLI)](docs/tasks.md#cd-014) | Mistral Vibe | [PR #35](https://github.com/MoviaQ/crashdb/pull/35) (połączony `ed4fb75`). Program `crashdb-cli` z komendami: `create`, żądania JSON (`get`, `scan`, `history`, zapis przez `changes` z `put`/`delete` — format z decyzji 0012), `check`, `settings`. Dodano API `Database::set_settings` i `Store::set_settings`. Testy w `crates/crashdb-cli/tests/cli.rs` (19 testów). `peer-pr-review` (OpenCode, rundy 1–4): PASS na `68961b9`. Lokalnie na macOS: `scripts/check.sh` OK. Nie sprawdzono: Linux i CI, pokrycie, mutanty, ręczny test instrukcji przez Macieja. |
| CD-030 | [Przetłumaczenie repozytorium na angielski](docs/tasks.md#cd-030) | OpenCode | [PR #34](https://github.com/MoviaQ/crashdb/pull/34) (połączony `78373bf`). Przetłumaczone: README, `AGENTS.md`, `docs/PLAN.md`, `docs/PROJEKT.md`, karty `docs/tasks.md`, decyzje 0001–0019 z angielskimi nazwami plików, komunikaty błędów, opisy pakietów, nazwy i komunikaty testów, skrypty oraz CI. `KANBAN.md` zostaje po polsku. Lokalnie na macOS: `scripts/check.sh` — OK. Nie sprawdzono: Linux, CI, `scripts/check.sh environment`, pokrycie i mutanty. |
| CD-013 | [Historia celów](docs/tasks.md#cd-013) | OpenCode | [PR #32](https://github.com/MoviaQ/crashdb/pull/32) (połączony `9132920`). Moduł `history` i testy `crates/crashdb/tests/history.rs`; [decyzja 0019](docs/decisions/0019-history-entry-format.md) zatwierdzona przez Macieja. `peer-pr-review` (OpenCode, rundy 1–4): PASS na `c1cc55a`. Lokalnie na macOS: `scripts/check.sh` OK (debug i release), `scripts/check.sh coverage` — 96,13% linii, `scripts/check.sh mutants` — 89 mutantów: 81 złapanych, 8 nie do zbudowania, 0 pominiętych. Nie sprawdzono: Linux i CI. |
| CD-012 | [Znacznik potwierdzenia i odmowa startu](docs/tasks.md#cd-012) | Claude Code | [PR #33](https://github.com/MoviaQ/crashdb/pull/33) (połączony `b4fbc63`). Moduł `mark`, `DiskFile::sync_soon`, czytanie dziennika po kawałku, testy `crates/crashdb/tests/mark.rs`; [decyzja 0018](docs/decisions/0018-confirmation-mark-format.md) zatwierdzona przez Macieja. Lokalnie na macOS: `scripts/check.sh` OK; `scripts/check.sh mutants` — 116 mutantów: 101 złapanych, 15 nie do zbudowania, 0 pominiętych. Nie sprawdzono: Linux i pokrycie (sprawdza CI), trwałość po prawdziwym zaniku prądu. |
| CD-011 | [Transakcje: cel, warunek, limity, odtwarzanie](docs/tasks.md#cd-011) | Claude Code | [PR #30](https://github.com/MoviaQ/crashdb/pull/30) (połączony `bee4afe`, gałąź `cd-011-transakcje`). Moduł `db` i testy `crates/crashdb/tests/db.rs`; [decyzja 0017](docs/decisions/0017-checkpoint-and-journal-lifecycle.md) zatwierdzona przez Macieja. Lokalnie na macOS: `scripts/check.sh` OK; `scripts/check.sh mutants` — 74 mutanty: 61 złapanych, 13 nie do zbudowania, 0 pominiętych. Znana luka do CD-012: uszkodzony dziennik (np. jeden zepsuty bajt) przy otwarciu jest po cichu ucinany i potwierdzone transakcje giną. Nie sprawdzono: czas checkpointu na Linuksie. |
| CD-029 | [Blokada pliku bazy](docs/tasks.md#cd-029) | Antigravity | [PR #27](https://github.com/MoviaQ/crashdb/pull/27) (połączony `66beae9`, 2026-12-23), gałąź `cd-029-blokada-pliku`. `DiskFile::try_lock` w bramce dyskowej (`RealFile` na `File::try_lock`, `SimFile` ze zwalnianiem przy `Drop` i awarii), blokada w `Store::create_with_cache` i `Store::open_with_cache` przed pierwszym odczytem/zapisem, błąd `StoreError::AlreadyOpen`. Testy `crates/crashdb/tests/lock.rs` (udawany dysk, prawdziwy plik, drugi proces + `kill -9`) oraz poprawki w `crates/crashdb/tests/store.rs`. Lokalnie na macOS: `scripts/check.sh` OK (fmt, clippy, doc, testy debug i release). Przegląd `peer-pr-review` (OpenCode, runda 1/3): PASS (`0d1b79b`), `cargo mutants --in-diff`: 10 caught / 4 unviable. W CI na `8b0f669`: `Rules`, `Tests (ubuntu-latest)`, `Tests (macos-latest)`, `Test quality` i `CI OK` — zielone. |
| CD-007 | [Usuwanie z drzewa](docs/tasks.md#cd-007) | Claude Code | [PR #22](https://github.com/MoviaQ/crashdb/pull/22) (połączony `36cac7d`, 2026-12-22). `Store::delete`, [decyzja 0015](docs/decisions/0015-internal-page-with-one-child.md) wybrana przez Macieja. Lokalnie na macOS: `scripts/check.sh` OK. Model z usuwaniem do pustej bazy, 600 checkpointów dopisywania i usuwania bez wzrostu pliku, awaria na każdej operacji checkpointu z usuwaniem (20 ziaren). W CI na `402d45d`: Linux i `Test quality` OK, testy macOS pominięte przez filtr. |
| CD-008 | [Cache stron](docs/tasks.md#cd-008) | OpenCode | [PR #23](https://github.com/MoviaQ/crashdb/pull/23) (połączony `4d1ce2e`, 2026-12-22), gałąź `cd-008-cache-stron`, kod `565d9f7` scalony z `main` po CD-007. Moduł `cache` (LRU, stała liczba ramek, strona w użyciu chroniona, brudna strona zapisywana przy wypychaniu na nowe miejsce) i drzewo czytające strony przez cache. Lokalnie na macOS: `scripts/check.sh` — OK (testy w debug i release), `scripts/check.sh coverage` — 96,64% linii, `scripts/check.sh mutants` — 102 mutanty: 80 złapanych, 22 nie do zbudowania, 0 pominiętych i 0 przekroczeń czasu; mały cache 1–3 ramki zgodny z modelem (także z usuwaniem do pustej bazy), awarie checkpointu przy 1–2 ramkach (10 ziaren) — OK. Nie sprawdzono: Linux i CI (sprawdza CI). |
| CD-010 | [Format dziennika i jego czytanie](docs/tasks.md#cd-010) | OpenCode | [PR #24](https://github.com/MoviaQ/crashdb/pull/24) (połączony `454e3e9`, 2026-12-22), kod `45fe29d`, gałąź `cd-010-dziennik`. Moduł `wal` (`Record`, `RecordBody`, `encode`, `decode_record`, `read`, `read_bytes`) i testy w `crates/crashdb/tests/wal.rs`. Lokalnie na macOS: `scripts/check.sh` (kod i testy w debug i release) — OK, `cargo test -p crashdb --test wal` — 20 passed, `cargo clippy --workspace --all-targets --all-features -- -D warnings` — OK. Testy: wszystkie typy i limity, każdy pojedynczy bit, ucięcie na każdym bajcie, skan po uszkodzeniu, rekordy ukryte w wartości (także przy prawdziwej pozycji i po uszkodzeniu), LSN `u64::MAX`. Przegląd: PASS (`1813eb2`), po rundzie bezpieczeństwa poprawiono powtórzony LSN `u64::MAX` (`09f779a`), a po `cargo mutants` w CI dodano test stałych i komunikatów błędów (`45fe29d`). Nie sprawdzono: Linux, pokrycie `cargo llvm-cov` i `cargo mutants` (sprawdza CI). Decyzja [0016](docs/decisions/0016-journal-format.md) zatwierdzona przez Macieja. |
| CD-009 | [Decyzja: format zapytań agenta i język nazw](docs/tasks.md#cd-009) | Claude Code + Maciej | [Decyzja 0012](docs/decisions/0012-agent-request-format.md) zatwierdzona przez Macieja 2026-12-23. [PR #28](https://github.com/MoviaQ/crashdb/pull/28), commit `7ac5a7e`. Tylko dokumentacja, kodu i testów nie zmieniano. |
| CD-000 | Etap 0: decyzje 0001–0011 i dokument projektu | Maciej + Claude Code | [PR #1](https://github.com/MoviaQ/crashdb/pull/1) (połączony `75d7763`). [docs/PROJEKT.md](docs/PROJEKT.md), [docs/decisions/](docs/decisions/). Tylko dokumentacja, kodu jeszcze nie ma. |
| CD-001 | [Szkielet projektu w Ruście i CI](docs/tasks.md#cd-001) | OpenCode | [PR #2](https://github.com/MoviaQ/crashdb/pull/2) (połączony `abaf258`, 2026-12-21). Workspace `crates/crashdb` i `crates/crashdb-cli`, CI na Ubuntu i macOS, `AGENTS.md`. Sprawdzone na macOS i w CI (Ubuntu i macOS zielone). |
| CD-002 | [Bramka dyskowa i prawdziwy plik](docs/tasks.md#cd-002) | Antigravity | [PR #3](https://github.com/MoviaQ/crashdb/pull/3) (połączony `7e626f2`, 2026-12-22), gałąź `cd-002-bramka-dyskowa`, head `0908b97`. Cechy `Disk`/`DiskFile`, `RealFs`/`RealFile` (`F_FULLFSYNC` na macOS, trwałe `create` z synchronizacją katalogu) oraz fail-closed `scripts/check-disk-gate.sh` w `scripts/check.sh`. Na CI (`0908b97`): `Rules`, `Tests` (Ubuntu i macOS), `Test quality` i `CI OK` — OK; `cargo mutants` 25 tested: 16 caught, 3 unviable, 6 MISSED (3 macOS-only + 3 `sync` → `Ok(())`; trwałość sprawdza CD-003/CD-017). Nie sprawdzono: `cargo-llvm-cov`/`cargo-mutants` lokalnie, trwałości po zaniku prądu i `F_FULLFSYNC` na różnych systemach plików macOS (CD-017). |
| CD-003 | [Udawany dysk](docs/tasks.md#cd-003) | Claude Code | [PR #8](https://github.com/MoviaQ/crashdb/pull/8) (połączony `0d697b3`, 2026-12-22), gałąź `claude/lucid-noether-810504`, kod: `4562970`, `f3b2c95`, `a31d525` i poprawki po przeglądzie. Moduł `sim` (`SimDisk`, `SimFile`, `Fault`). Lokalnie na macOS `scripts/check.sh`: OK, w tym 29 testów `sim_disk` w debug i release. Program bez `sync` traci potwierdzone dane, ten sam program z `sync` nie traci nic (300 ziaren × każdy moment awarii). Plik może zginąć tylko przy awarii lub błędzie w trakcie `create`, bo bramka obiecuje trwałe `create`. Pokrycie i `cargo mutants` sprawdza tylko CI. Nie sprawdzono: zgodności modelu z prawdziwym dyskiem po zaniku prądu. Zjawiska, których model nie pokazuje (np. uszkodzenie sąsiednich bajtów w tym samym sektorze), wymienia początek `sim.rs`. |
| CD-004 | [Format strony i superblocku](docs/tasks.md#cd-004) | Antigravity | [PR #4](https://github.com/MoviaQ/crashdb/pull/4) (połączony `e7ceb65`, 2026-12-21). Moduły `checksum` (CRC32C) i `format` (strona 4096 B, superblock 4096 B, `select_superblock`, odmowa przy nieznanej wersji). Dostosowane do reguł CD-024 w `cc6b16b`. |
| CD-005 | [Drzewo B+: zapis, odczyt, skan](docs/tasks.md#cd-005) | Claude Code | [PR #6](https://github.com/MoviaQ/crashdb/pull/6) (połączony `bbfa9ac`, 2026-12-22). Kod w commitach `a37477f`, `4167d1b`, `46acc9a`, `441b463` i `2473db0` (układ strony z [decyzji 0013](docs/decisions/0013-frozen-page-and-amendments.md), część 1). Moduł `tree` (`insert`, `get`, `scan`, `check`) i `tree/node` (układ wpisów na stronie). Sprawdzone na macOS: `scripts/check.sh` — OK, testy 100/100 w wersji zwykłej i `--release` (po dołączeniu `main` z CD-003), w tym losowe operacje porównane z `BTreeMap`, klucze z długim wspólnym początkiem, 100 tys. kluczy i 500 wpisów o maksymalnym rozmiarze; budowa drzewa sprawdzana po każdej serii. Ręcznie zepsuty kod (31 usterek): 29 złapanych, 2 pokazały zbędne porównania, które usunięto. Po przeglądzie: `get`, `insert` i `scan` zgłaszają cykl zamiast się zawieszać, a układ strony jest liczony w jednym miejscu; 110 kolejnych usterek w `tree.rs` i `node.rs`: 109 złapanych, 1 zawieszała wyszukiwanie, więc zmieniono tam pętlę. Liczba stron przed i po zmianie układu: historia 3184 → 2268, małe wartości 1637 → 1097, wartości 400 B 4717 → 4782. Koszt: skan i wstawianie wolniejsze, liczby w decyzji 0013. Nie sprawdzono lokalnie: Linux, pokrycie i `cargo mutants` (sprawdza to CI); szybkość względem innych baz (CD-018). |
| CD-006 | [Copy-on-write, checkpoint i ponowne otwarcie](docs/tasks.md#cd-006) | Claude Code | [PR #17](https://github.com/MoviaQ/crashdb/pull/17) (połączony `1dd9a5c`, 2026-12-22), gałąź `cd-006-copy-on-write`, kod: `c7d43af`. Moduł `store` (`create`, `open`, `checkpoint`), poprawki obok stron w `tree`. Lokalnie na macOS: `scripts/check.sh` OK. Awaria i błąd na każdej operacji checkpointu (40 ziaren) i tworzenia bazy (100 ziaren), 100 tys. kluczy na prawdziwym pliku, plik nie rośnie przez 500 checkpointów. 18 ręcznych sabotaży złapanych, `cargo mutants` bez `MISSED` i bez zapętleń. [Decyzja 0014](docs/decisions/0014-data-file-layout.md) zatwierdzona przez Macieja. W CI: Linux, macOS, pokrycie i `cargo mutants` OK na `d99e0ad` (ostatni commit PR); pokrycie 97,86% linii zmierzone na `cec19f5`. Nie sprawdzono: trwałości po prawdziwym zaniku prądu (jest tylko symulacja; CD-017 też tego nie sprawdzi). |
| CD-024 | [Ścisłe CI dla pracy agentów](docs/tasks.md#cd-024) | Claude Code | [PR #5](https://github.com/MoviaQ/crashdb/pull/5) (połączony `7301224`, 2026-12-21). Dodatkowo w `c9cfea1` usunięto workflow `Strażnik` i wymóg etykiety `zgoda-macieja`. |
| CD-025 | [Walidacja nazw plików w bramce dyskowej](docs/tasks.md#cd-025) ([#11](https://github.com/MoviaQ/crashdb/issues/11)) | OpenCode | [PR #16](https://github.com/MoviaQ/crashdb/pull/16) (połączony `7ebadf6`, 2026-12-22), kod `e7a1cd4`. Lokalnie na macOS `scripts/check.sh` — OK, `cargo test -p crashdb --lib rejects_invalid_file_names` — 2 passed, `python3 scripts/check_repo.py` — 0 błędów. W CI na `1d30a6a`: `scripts/check.sh` kod i otoczenie, testy na Ubuntu i macOS, pokrycie i `cargo mutants` — OK. |
| CD-026 | [Uszczelnienie bramki CI i filtra macOS](docs/tasks.md#cd-026) ([#12](https://github.com/MoviaQ/crashdb/issues/12), [#13](https://github.com/MoviaQ/crashdb/issues/13)) | OpenCode | [PR #18](https://github.com/MoviaQ/crashdb/pull/18) (połączony `90cf7b3`, 2026-12-22), kod `74c529e`, `dd6015c` i `1f51872`. Lokalnie na macOS `scripts/check.sh` (kod i testy w debug i release) — OK, `sh scripts/test-check-disk-gate.sh` — OK, `python3 scripts/check_repo.py` — 0 błędów, filtr `czy-macos` sprawdzony ręcznie dla `disk.rs`, `disk/...`, `Cargo.toml` i plików spoza filtra. W CI na `b13940c`: `scripts/check.sh` kod i otoczenie, testy na Ubuntu i macOS, pokrycie i `cargo mutants` — OK. |
| CD-027 | [Ścisły warunek separatora w `Tree::check`](docs/tasks.md#cd-027) ([#14](https://github.com/MoviaQ/crashdb/issues/14)) | OpenCode | [PR #19](https://github.com/MoviaQ/crashdb/pull/19) (połączony `56888b2`, 2026-12-22), kod `c36bbfe`. Lokalnie na macOS `scripts/check.sh` — OK, `cargo test -p crashdb --lib check_reports_an_internal_separator_equal_to_the_lower_bound` — 1 passed, `python3 scripts/check_repo.py` — 0 błędów. W CI na `428141d`: `scripts/check.sh` kod i otoczenie, testy na Ubuntu, pokrycie i `cargo mutants` — OK. Testy na macOS CI pominęło, bo zmiana nie dotyczy platformy. |
| CD-028 | [Aktualizacja `README.md` i karty CD-024](docs/tasks.md#cd-028) ([#15](https://github.com/MoviaQ/crashdb/issues/15)) | Mistral Vibe | [PR #20](https://github.com/MoviaQ/crashdb/pull/20) (połączony `04c55de`, 2026-12-22), kod `5217f55`. Lokalnie na macOS `scripts/check.sh` — OK (testy w debug i release), `python3 scripts/check_repo.py` — 0 błędów. W CI na `1c2bbad`: `scripts/check.sh` kod i otoczenie, testy na Ubuntu, pokrycie i `cargo mutants` — OK. Testy na macOS CI pominęło, bo zmiana nie dotyczy platformy. |

## Dziennik

- 2026-12-21: Maciej zatwierdził dokument projektu i decyzję 0011. Powstała tablica i karty CD-001–CD-023.
- 2026-12-21: Połączono z `main`: CD-001 (PR #2, `abaf258`), CD-004 (PR #4, `e7ceb65`) i CD-024 (PR #5, `7301224`), następnie w `c9cfea1` usunięto workflow `Strażnik`.
- 2026-12-22: Zaktualizowano tablicę do faktycznego stanu repo i PR-ów: CD-001, CD-004 i CD-024 w „Gotowe”; CD-002 (PR #3, draft) i CD-005 (PR #6, draft) w „Przegląd”. Otwarty jest też PR #7 (`ci/relax-agent-blockers`).
- 2026-12-22: Połączono CD-002 (PR #3, `7e626f2`) i PR #7 (`06ae59b`). Claude Code przejął CD-003.
- 2026-12-22: Połączono CD-003 (PR #8, `0d697b3`) i CD-005 (PR #6, `bbfa9ac`). CD-006 i CD-010 mają spełniony warunek startu.
- 2026-12-22: Skan repozytorium wykrył 5 problemów (#11–#15). Pogrupowano je w 4 paczki PR: CD-025–CD-028.
- 2026-12-22: Maciej zatwierdził decyzję 0014. Doszła karta CD-029 (blokada pliku bazy).
- 2026-12-22: Połączono CD-006 (PR #17, `1dd9a5c`). CD-007, CD-008 i CD-029 mają spełniony warunek startu.
- 2026-12-22: CD-025 (PR #16, `7ebadf6`), CD-026 (PR #18, `90cf7b3`), CD-027 (PR #19, `56888b2`) i CD-028 (PR #20, `04c55de`) są połączone z `main`; przeniesiono je do „Gotowe”.
- 2026-12-22: Połączono CD-007 (PR #22, `36cac7d`), CD-008 (PR #23, `4d1ce2e`) i CD-010 (PR #24, `454e3e9`); przeniesiono je do „Gotowe”.
- 2026-12-23: Zaktualizowano README i porządek tablicy po scaleniu CD-007, CD-008 i CD-010.
- 2026-12-23: Maciej zatwierdził decyzję 0012 (CD-009). CD-011 ma spełniony warunek startu. Doszła karta CD-030 (tłumaczenie na angielski).
- 2026-12-23: Antigravity ukończył CD-029 ([PR #27](https://github.com/MoviaQ/crashdb/pull/27), `0d1b79b`); `peer-pr-review` PASS, przeniesiono do „Przegląd”.
- 2026-12-23: Połączono CD-029 ([PR #27](https://github.com/MoviaQ/crashdb/pull/27), `66beae9`); przeniesiono CD-029 do „Gotowe” i CD-030 do „Gotowe do wzięcia”.
- 2026-12-23: OpenCode skończył CD-013 ([PR #32](https://github.com/MoviaQ/crashdb/pull/32)): decyzja 0019 zatwierdzona, `peer-pr-review` PASS po 4 rundach na `c1cc55a` (po scaleniu z `main` b4fbc63 / CD-012); czeka na scalenie.
- 2026-12-23: Antigravity przygotował CD-015 ([PR #37](https://github.com/MoviaQ/crashdb/pull/37), `8180818`): zestaw 1000 scenariuszy awarii (po 100 na każdy z 10 momentów z sekcji 8) i 200 losowych + 6 celowanych uszkodzeń dysku, raport widoczny w `scripts/check.sh`, powtarzanie ziarna przez `CRASHDB_SEED`. Przeniesiono do „Przegląd”; CD-016 zostaje w backlogu do scalenia CD-015.
- 2026-12-23: Scalono CD-012 (PR #33, `b4fbc63`) i CD-013 (PR #32, `9132920`); przeniesiono je do „Gotowe”. Mistral Vibe przejął CD-014 (CLI).
- 2026-12-23: OpenCode przejął CD-030 i przetłumaczył repozytorium na angielski (`c1e03f3`); KANBAN.md zostaje po polsku, reports/ usunięte. Scalono jako PR #34 (`78373bf`).
- 2026-12-23: Mistral Vibe ukończył CD-014 (gałąź `cd-014-cli`, commit `d244989`): program `crashdb-cli` z komendami create, żądaniami JSON, check i settings. `scripts/check.sh` OK lokalnie na macOS. Przeniesiono do „Przegląd”. CD-015 przeniesiono do „Gotowe do wzięcia”.
- 2026-12-23: `peer-pr-review` dla CD-014 (PR #35): 4 rundy, PASS na `68961b9`. Poprawiono: ścisła walidacja JSON, duplikaty kluczy (w tym escapowane), UTF-8 `not_text`, ISO-8601 czas, JSON błędy, komentarze.
- 2026-12-23: Scalono CD-014 (PR #35, `ed4fb75`); przeniesiono do „Gotowe”. Mistral Vibe przejął CD-017 (kill -9 na prawdziwym pliku).
- 2026-12-23: Scalono CD-017 (PR #36, `842497f`, head `f242537`); przeniesiono do „Gotowe”. CI na `main` nie uruchomiło kroków od 11:03Z — joby kończą się błędem „recent account payments have failed or spending limit” (limit rozliczeń GitHub Actions); zieloność `CI OK` trzeba potwierdzić po naprawieniu konta.
- 2026-12-23: Przegląd całego kodu (5 subagentów: warstwa dyskowa/WAL/format, store/cache/drzewo, transakcje/historia, CLI, testy/CI/dokumentacja). Zgłoszono 22 issues ([#38](https://github.com/MoviaQ/crashdb/issues/38)–[#59](https://github.com/MoviaQ/crashdb/issues/59)) i spakowano je w 9 paczek PR: CD-031–CD-039 (karty w `docs/tasks.md`). Gotowe do wzięcia: CD-031, CD-032, CD-033, CD-035; pozostałe z warunkami startu w backlogu. Poprawiono też nieaktualne wpisy tablicy (CD-017, nazwy komend `coverage`/`mutants`, opis CLI). Nie sprawdzono: `cargo mutants`/`llvm-cov` lokalnie, CI na GitHubie (limit rozliczeń).
- 2026-12-23: Mistral Vibe ukończył CD-035 ([PR #61](https://github.com/MoviaQ/crashdb/pull/61)): `peer-pr-review` PASS po 2 rundach na `d23ec19`. Scalono jako `d1884e0`; przeniesiono do „Gotowe”.
- 2026-12-25: OpenCode przejął CD-033. Maciej zatwierdził rozszerzenie skanu o licznik `skipped` (decyzja 0012 zaktualizowana). Kod `b53aaa8`, poprawki po recenzji `63726e5` i `4c4b066`; `peer-pr-review` (OpenCode `t7s`, rundy 1–3/3): PASS na `4c4b066`, runda bezpieczeństwa bez otwartych defektów po poprawce. Przeniesiono do „Przegląd”.
