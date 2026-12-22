# Plan MVP: baza danych, którą możesz zabić w połowie zapisu

Szczegóły działania i gwarancje: [dokument projektu](PROJEKT.md).

## Wizja

Zbudować od zera mały silnik bazy klucz–wartość z wizualizatorem wnętrza.
Demo ma jedną obietnicę: **zatwierdzone dane przetrwają ubicie procesu w dowolnym momencie, a niedokończona transakcja zniknie bez uszkodzenia bazy.**

To nie jest klon PostgreSQL ani SQLite. To jest projekt systemowy pokazujący strony dyskowe, drzewo B+, dziennik WAL, transakcje, odzyskiwanie po awarii i testowanie poprawności.

## Rekomendowany stack MVP

- **Rdzeń: Rust** ([decyzja 0001](decisions/0001-rust-zamiast-go.md)) — surowy kompilator działa jak dodatkowy recenzent kodu pisanego przez AI.
- **Wizualizator: statyczny odtwarzacz nagranych zdarzeń** ([decyzja 0003](decisions/0003-odtwarzacz-zdarzen-zamiast-wizualizatora-na-zywo.md)) — drzewo B+, strony, cache, WAL i oś czasu odzyskiwania; GitHub Pages. React + TypeScript czy czysty JavaScript: do ustalenia.
- **Komunikacja: plik dziennika zdarzeń** — silnik zapisuje zdarzenia, strona je odtwarza. Bez serwera; wersja na żywo możliwa później.
- **CI: GitHub Actions** — testy jednostkowe, testy własnościowe i testy awarii.

## Zakres MVP

### W zakresie

- Klucze i wartości jako ciągi bajtów z limitem rozmiaru: klucz do 128 B, wartość do 1 KB, transakcja do 1000 zmian ([decyzja 0009](decisions/0009-limity-rozmiaru.md)).
- Operacje: `Put`, `Get`, `Delete`, skanowanie zakresu kluczy.
- Dla agentów ([decyzja 0004](decisions/0004-cel-i-warunek-w-mvp.md)): **cel** transakcji zapisany w WAL i **warunek** zapisu (compare-and-set). Historia celów w bazie: ostatnie 100 000 transakcji, tylko do odczytu ([decyzja 0006](decisions/0006-historia-celow-w-bazie.md)). Ustawienie bazy „wymagaj celu” ([decyzja 0007](decisions/0007-cel-w-begin-i-ustawienie-wymagaj-celu.md)).
- Strony o stałym rozmiarze 4 KB.
- Drzewo B+ zapisywane na stronach.
- Cache stron o stałej liczbie ramek, z polityką LRU lub clock.
- Wiele otwartych transakcji, zatwierdzanych po kolei; odczyty widzą ostatni zatwierdzony stan.
- Zatwierdzanie grupowe: jeden `fsync` dla transakcji zatwierdzanych w tym samym czasie ([decyzja 0011](decisions/0011-cel-wydajnosci-i-zatwierdzanie-grupowe.md)).
- Dziennik WAL z sumami kontrolnymi.
- Checkpoint zapisujący brudne strony i skracający WAL.
- Odzyskiwanie po ubiciu procesu.
- Dziennik zdarzeń silnika (plik).
- Odtwarzacz: drzewo, strony, cache, WAL, transakcje i odzyskiwanie krok po kroku, odtwarzane z nagranych scenariuszy awarii.
- Nagranie terminala jako dodatek.
- Benchmark z SQLite i LMDB. Cel: przy wielu agentach naraz szybsze zatwierdzanie małych transakcji niż SQLite, przy tej samej trwałości ([decyzja 0011](decisions/0011-cel-wydajnosci-i-zatwierdzanie-grupowe.md)).

### Poza zakresem MVP

- Budżet odpowiedzi i tryb podglądu z odnogami dla agentów (wersja 2, decyzja 0004).
- Wartości „przed → po” we wpisach historii celów (wersja 2, decyzja 0006).
- Wizualizator połączony na żywo z działającą bazą (decyzja 0003).
- SQL i planowanie zapytań.
- MVCC i równoległe wykonywanie zatwierdzeń.
- Serwer sieciowy; „wielu agentów” to w MVP wiele wątków jednego programu.
- Replikacja, Raft i rozproszenie.
- Kompresja, szyfrowanie i duże wartości przekraczające stronę. Wyjątek: wspólny początek kluczy zapisany raz na stronę i skrócone klucze na stronach wewnętrznych ([decyzja 0013](decisions/0013-zamrozona-strona-i-poprawki.md)).
- Łączenie częściowo pustych węzłów B+ po usunięciach. Wpis znika od razu, a pusty liść wraca do puli wolnych stron ([decyzja 0010](decisions/0010-ustalenia-z-dokumentu-projektu.md)).

## Architektura

```text
Odtwarzacz (strona statyczna)
      ▲  czyta plik dziennika zdarzeń
      │
Silnik Rust + CLI
      │
      ├── Transaction manager
      ├── B+ tree
      ├── Buffer pool
      ├── WAL
      └── Page file + superblock
            │
            └── Bramka dyskowa: prawdziwy plik albo udawany dysk w testach
```

Pliki na dysku, format rekordów, checkpoint i start po awarii opisuje wyłącznie
[dokument projektu](PROJEKT.md).

## Kierunek rozwoju: baza bezpieczna dla agentów AI

Status: pomysł przyjęty 2026-12-20. Cel i warunek wchodzą do MVP, budżet i tryb podglądu do wersji 2 ([decyzja 0004](decisions/0004-cel-i-warunek-w-mvp.md)).

**Idea.** Agent AI jest użytkownikiem bazy z innymi potrzebami niż człowiek: myli się i zgaduje klucze, ma ograniczone okno kontekstu, ponawia operacje po przerwie i wymaga nadzoru człowieka. Zamiast SQL agent wysyła **zapytanie z intencją**: format zaprojektowany od początku pod te potrzeby.

Każde zapytanie agenta niesie cztery elementy:

1. **Cel**: jedno zdanie „po co” (np. „przenoszę zamówienie 42 do zrealizowanych”). Zapisywany w historii razem ze zmianą, więc później widać nie tylko co się zmieniło, ale i dlaczego. Historia obejmuje ostatnie 100 000 transakcji i jest tylko do odczytu; cel to deklaracja agenta, nie dowód ([decyzja 0006](decisions/0006-historia-celow-w-bazie.md)).
2. **Warunek**: „zmień tylko, jeśli obecna wartość to X” (compare-and-set). Gdy agent działa na nieaktualnej wiedzy, baza odmawia zamiast nadpisać.
3. **Budżet**: limit rozmiaru odpowiedzi dopasowany do okna kontekstu agenta. Większe wyniki przychodzą porcjami.
4. **Tryb podglądu**: zmiany trafiają najpierw na odnogę agenta (jak gałąź w gicie). Baza pokazuje różnicę „przed → po”, a człowiek lub reguła zatwierdza scalenie albo odrzuca całość.

Odpowiedzi bazy wyjaśniają błędy i podpowiadają, zamiast zwracać samo „nie znaleziono” (np. „klucza `zamowienie/042` nie ma; podobne: `zamowienia/042`”).

**Powiązanie z resztą planu.** Odnogi i cofanie w czasie są tanie przy zapisie stron copy-on-write (stare wersje stron zostają na dysku), który przyjęła [decyzja 0005](decisions/0005-zapis-stron-copy-on-write.md).

**Uczciwie o nowości.** Pojedyncze elementy istnieją (odnogi baz: Dolt, Neon; warunkowy zapis: compare-and-set). Nowe jest złożenie ich w jeden format zaprojektowany dla agenta jako użytkownika.

## Kamienie milowe

Zadania i ich status: [KANBAN.md](../KANBAN.md).

0. **Specyfikacja i testy modelu** (3–5 h) — formaty, punkty awarii, model referencyjny na mapie. Gotowe, gdy wiadomo, które dane przetrwają każdą awarię.
1. **Bramka dyskowa, udawany dysk, strony i drzewo B+** (16–26 h) — udawany dysk z awariami gotowy przed drzewem; 100 tys. losowych kluczy przetrwa zamknięcie i ponowne otwarcie, skanowanie zakresu poprawne; usuwanie wpisów i pustych liści działa.
2. **Cache stron** (8–12 h) — przy małym cache'u widać wypieranie, wyniki poprawne.
3. **WAL i transakcje** (10–16 h) — zatwierdzona transakcja przetrwa restart, wycofana lub niedokończona nie zmienia danych.
4. **Ubijanie i odzyskiwanie** (8–14 h) — co najmniej 1 000 losowych scenariuszy awarii kończy się poprawnym stanem; celowo zepsuty silnik zostaje wykryty.
5. **Benchmark i zatwierdzanie grupowe** (6–10 h + grupowanie) — najpierw pomiar, potem grupowanie, potem ponowny pomiar i te same testy awarii.
6. **Wizualizator i opakowanie portfolio** (6–10 h + wizualizator) — jedna komenda, GIF, README, zielone CI.

Kolejność: silnik, testy i CLI do końca etapu 4; wizualizator po nich.

## Definicja ukończenia

1. Demo działa jedną komendą.
2. Można zapisać dane, ubić bazę podczas transakcji, uruchomić ją ponownie i zobaczyć poprawne odzyskiwanie.
3. Testy własnościowe i testy awarii przechodzą w CI.
4. README wyjaśnia architekturę, gwarancje, ograniczenia i wyniki benchmarku.
5. Film lub GIF pokazuje główną obietnicę w mniej niż minutę.
