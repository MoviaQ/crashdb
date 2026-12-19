# Plan MVP: baza danych, którą możesz zabić w połowie zapisu

## Wizja

Zbudować od zera mały silnik bazy klucz–wartość z wizualizatorem wnętrza.
Demo ma jedną obietnicę: **zatwierdzone dane przetrwają ubicie procesu w dowolnym momencie, a niedokończona transakcja zniknie bez uszkodzenia bazy.**

To nie jest klon PostgreSQL ani SQLite. To jest projekt systemowy pokazujący strony dyskowe, drzewo B+, dziennik WAL, transakcje, odzyskiwanie po awarii i testowanie poprawności.

## Rekomendowany stack MVP

- **Rdzeń: Go** — najszybsza droga do ukończenia, dobre testy, prosty model współbieżności, jeden plik binarny.
- **Wizualizator: React + TypeScript** — drzewo B+, strony, cache, WAL i oś czasu odzyskiwania.
- **Komunikacja: HTTP + WebSocket/SSE** — silnik wysyła zdarzenia do wizualizatora.
- **CI: GitHub Actions** — testy jednostkowe, testy własnościowe i testy awarii.

## Zakres MVP

### W zakresie

- Klucze i wartości jako ciągi bajtów z limitem rozmiaru, np. klucz do 128 B, wartość do 1 KB.
- Operacje: `Put`, `Get`, `Delete`, skanowanie zakresu kluczy.
- Strony o stałym rozmiarze 4 KB.
- Drzewo B+ zapisywane na stronach.
- Cache stron o stałej liczbie ramek, z polityką LRU lub clock.
- Jedna aktywna transakcja zapisująca naraz; odczyty widzą ostatni zatwierdzony stan.
- Dziennik WAL z sumami kontrolnymi.
- Checkpoint zapisujący brudne strony i skracający WAL.
- Odzyskiwanie po ubiciu procesu.
- Wizualizator: drzewo, strony, cache, WAL, transakcje, przycisk ubicia i odtwarzanie odzyskiwania krok po kroku.
- Benchmark porównawczy z SQLite jako kontekstem, bez twierdzenia, że MVP ma być szybsze.

### Poza zakresem MVP

- SQL i planowanie zapytań.
- MVCC i równoległe transakcje zapisujące.
- Replikacja, Raft i rozproszenie.
- Kompresja, szyfrowanie i duże wartości przekraczające stronę.
- Pełne łączenie węzłów B+ po usunięciach; MVP używa tombstone'ów i okresowego przebudowania drzewa (ograniczenie jawnie opisane i przetestowane).

## Architektura

```text
React visualizer
      │  HTTP / WebSocket events
      ▼
Go server / CLI
      │
      ├── Transaction manager
      ├── B+ tree
      ├── Buffer pool
      ├── WAL
      └── Page file + superblock
```

### Pliki danych

- `data.db` — strony drzewa B+ i superblock.
- `data.wal` — rekordy dziennika od ostatniego checkpointu.

### Strona

Nagłówek strony: typ (wewnętrzna, liść, wolna), identyfikator, liczba wpisów, numer generacji lub LSN, CRC.

Superblock: identyfikator korzenia, liczba stron, ostatni checkpoint, generacja. Dwie kopie z CRC — po awarii wybierana najnowsza poprawna.

### WAL

Rekord: długość, LSN, identyfikator transakcji, typ (`Begin`, `Put`, `Delete`, `Commit`, `Abort`, `Checkpoint`), klucz i wartość, CRC całego rekordu.

Zasada: rekordy transakcji i `Commit` trafiają na dysk przez `fsync`, zanim transakcja zostanie uznana za zatwierdzoną.

### Semantyka transakcji MVP

1. Transakcja zbiera operacje w pamięci i dopisuje je do WAL.
2. Po `Commit` i `fsync` WAL operacje są stosowane do drzewa B+ w cache'u stron.
3. Po awarii silnik odtwarza z WAL tylko transakcje z poprawnym rekordem `Commit`.
4. Operacje są idempotentne.
5. Uszkodzony lub częściowo zapisany końcowy rekord WAL jest odrzucany na podstawie długości i CRC.

### Checkpoint

1. Zapisz wszystkie brudne strony.
2. `fsync` pliku danych.
3. Zapisz nowy superblock.
4. `fsync`.
5. Dopiero wtedy skróć lub zresetuj WAL.

Checkpoint odbywa się tylko między transakcjami.

## Do rozstrzygnięcia w etapie 0

**Sposób zapisu stron.** Odtwarzanie logicznych operacji z WAL nie naprawi drzewa, którego strony zostały nadpisane w miejscu tylko częściowo (np. nowy liść po podziale zapisany, rodzic nie). Odtwarzanie wymaga spójnego drzewa z ostatniego checkpointu. Warianty:

1. **Copy-on-write (zalecany)** — strony nigdy nie są nadpisywane w miejscu; checkpoint przełącza korzeń w superblocku (jak LMDB, bbolt).
2. **Brak zapisu przed checkpointem** — brudne strony zostają w pamięci; pełny cache wymusza checkpoint.
3. **Pełne obrazy stron w WAL** (jak PostgreSQL).

**Testy awarii.** `kill -9` nie sprawdza `fsync` (dane są już w pamięci systemu). Potrzebna warstwa symulowanego dysku, która przy „awarii” odrzuca niezsynchronizowane zapisy i ucina strony w połowie. Na macOS trwały zapis wymaga `F_FULLFSYNC`.

## Kamienie milowe

0. **Specyfikacja i testy modelu** (3–5 h) — formaty, punkty awarii, model referencyjny na mapie. Gotowe, gdy wiadomo, które dane przetrwają każdą awarię.
1. **Strony i drzewo B+** (10–16 h) — 100 tys. losowych kluczy przetrwa zamknięcie i ponowne otwarcie, skanowanie zakresu poprawne.
2. **Cache stron** (8–12 h) — przy małym cache'u widać wypieranie, wyniki poprawne.
3. **WAL i transakcje** (10–16 h) — zatwierdzona transakcja przetrwa restart, wycofana lub niedokończona nie zmienia danych.
4. **Ubijanie i odzyskiwanie** (8–14 h) — co najmniej 1 000 losowych scenariuszy awarii kończy się poprawnym stanem.
5. **Usuwanie, porządkowanie, benchmark** (6–10 h).
6. **Wizualizator i opakowanie portfolio** (6–10 h + wizualizator) — jedna komenda, GIF, README, zielone CI.

Kolejność: silnik, testy i CLI do końca etapu 4; wizualizator po nich.

## Definicja ukończenia

1. Demo działa jedną komendą.
2. Można zapisać dane, ubić bazę podczas transakcji, uruchomić ją ponownie i zobaczyć poprawne odzyskiwanie.
3. Testy własnościowe i testy awarii przechodzą w CI.
4. README wyjaśnia architekturę, gwarancje, ograniczenia i wyniki benchmarku.
5. Film lub GIF pokazuje główną obietnicę w mniej niż minutę.
