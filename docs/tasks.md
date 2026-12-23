# crashdb — karty zadań

Wymagania dla wykonawcy, który nie zna wcześniejszych rozmów. Status i właściciel
są tylko w [KANBAN.md](../KANBAN.md). Zasady działania bazy są w
[dokumencie projektu](PROJEKT.md); karta ich nie powtarza, tylko wskazuje sekcję.

## Wspólny sposób odbioru

1. Przejmij jedno zadanie w tablicy. Nie dodawaj funkcji z późniejszych kart.
2. Testy powstają razem z kodem i obejmują też błędy, nie tylko udane przypadki.
3. Formatowanie, linter i wszystkie testy przechodzą lokalnie i w CI.
4. Silnik sięga po dysk tylko przez bramkę z CD-002.
5. Wpisz dowód i ograniczenia w tablicy. Czego nie sprawdzono, to też wpisz.
6. Gdy kod i dokument projektu się nie zgadzają, zatrzymaj się i zgłoś to.

---

## CD-001

**Szkielet projektu w Ruście i CI** · 🟢 Łatwe

**Po co:** od pierwszego dnia każda zmiana jest sprawdzana automatycznie.

**Wymagania:**
- Projekt Rust: biblioteka z silnikiem i osobny mały program.
- GitHub Actions: `cargo fmt --check`, `cargo clippy` z ostrzeżeniami jako błędami,
  `cargo test`, na Linuksie i macOS.
- `AGENTS.md` z zasadami pracy w repo i komendami sprawdzającymi.

**Odbiór:** CI jest zielone, a celowo zepsuty test je zatrzymuje.

## CD-002

**Bramka dyskowa i prawdziwy plik** · 🟡 Średnie · po CD-001

**Po co:** jedno miejsce, przez które silnik dotyka dysku. Dzięki temu w testach
można podstawić udawany dysk ([decyzja 0002](decisions/0002-symulowany-dysk-od-etapu-1.md)).

**Wymagania:**
- Operacje: odczyt, zapis, `fsync`, skrócenie pliku, rozmiar, utworzenie pliku.
- Wersja na prawdziwym pliku. Na macOS trwały zapis przez `F_FULLFSYNC`.
- Utworzenie pliku jest trwałe, razem z wpisem w katalogu.
- Każdy błąd dysku wraca do wywołującego, nic nie jest połykane.

**Odbiór:** testy zapisu i odczytu na prawdziwym pliku; sprawdzenie w CI, że reszta
silnika nie używa plików z pominięciem bramki.

## CD-003

**Udawany dysk** · 🔴 Trudne · po CD-002

**Po co:** pozwala odciąć prąd w dowolnym momencie i powtórzyć to co do bajta.

**Wymagania:**
- Zapisy bez `fsync` mogą po awarii zginąć, zostać ucięte lub przetrwać w innej
  kolejności. Dotyczy to też skrócenia i utworzenia pliku.
- Zapisy po `fsync` zawsze przetrwają.
- Awaria na wybranej operacji, także w trakcie zapisu i `fsync`.
- Na żądanie: błąd operacji oraz uszkodzenie danych już zapisanych.
- Wszystko wynika z jednego ziarna.

**Odbiór:** to samo ziarno daje ten sam wynik. Osobny test pokazuje każdy rodzaj
awarii. Mały przykładowy program bez `fsync` zostaje przyłapany na utracie danych.

## CD-004

**Format strony i superblocku** · 🟡 Średnie · po CD-001

**Po co:** ustala, jak dane wyglądają na dysku i jak poznać uszkodzenie.

**Wymagania:** pola z [sekcji 3](PROJEKT.md#3-co-leży-na-dysku); wybór poprawnego
superblocku z wyższą generacją; odmowa przy nieznanej wersji formatu.

**Odbiór:** zapis i odczyt dają to samo dla losowych danych. Zmiana dowolnego
pojedynczego bitu zostaje wykryta. Losowe bajty nigdy nie wywracają programu.

## CD-005

**Drzewo B+: zapis, odczyt, skan** · 🔴 Trudne · po CD-004

**Po co:** szybkie znajdowanie kluczy.

**Wymagania:** wstawianie, nadpisywanie, odczyt, skan zakresu, podział pełnych
stron; klucze i wartości o maksymalnych rozmiarach z [decyzji 0009](decisions/0009-limity-rozmiaru.md).

**Odbiór:** losowe operacje dają te same wyniki co zwykła mapa w pamięci (model).
Po każdej serii sprawdzana jest poprawność budowy drzewa. Przechodzi 100 tys. kluczy.

## CD-006

**Copy-on-write, checkpoint i ponowne otwarcie** · 🔴 Trudne · po CD-003 i CD-005

**Po co:** stara wersja danych zostaje cała, dopóki nowa nie jest bezpieczna
([decyzja 0005](decisions/0005-zapis-stron-copy-on-write.md)).

**Wymagania:** kroki 1–4 i 6 z [sekcji 4](PROJEKT.md#4-checkpoint) (dziennik dojdzie
w CD-011); kroki 1–2 z [sekcji 5](PROJEKT.md#5-start-po-awarii); tworzenie nowej bazy
odporne na awarię; poprawki obok stron i składanie ich raz na checkpoint, z pełnymi
stronami przy dopisywaniu ([decyzja 0013](decisions/0013-zamrozona-strona-i-poprawki.md), część 2).

**Odbiór:** awaria na każdej operacji dyskowej checkpointu zostawia pełną starą albo
pełną nową wersję. 100 tys. kluczy przetrwa zamknięcie i otwarcie. Przy powtarzanych
zmianach plik nie rośnie bez końca.

## CD-007

**Usuwanie z drzewa** · 🟡 Średnie · po CD-006

**Po co:** potrzebne użytkownikom i historii celów, która kasuje stare wpisy.

**Wymagania:** [sekcja 7](PROJEKT.md#7-usuwanie); pusty liść znika, a jego strona
wraca do użycia po checkpoincie.

**Odbiór:** testy z modelem obejmują usuwanie, także do pustej bazy. Dodawanie na
końcu i usuwanie z początku, jak w historii, nie powiększa pliku bez końca.

## CD-008

**Cache stron** · 🟡 Średnie · po CD-006

**Po co:** baza większa niż pamięć nadal działa, a częste odczyty są szybkie.

**Wymagania:** stała liczba miejsc; zmieniona strona wyrzucana z pamięci trafia na
nowe miejsce, nigdy na stronę z zapisanej wersji; strona w użyciu nie jest wyrzucana.

**Odbiór:** przy bardzo małym cache'u wyniki zgadzają się z modelem, a testy awarii
z CD-006 nadal przechodzą.

## CD-009

**Decyzja: format zapytań agenta i język nazw** · 🟢 Łatwe · Maciej + AI

**Po co:** to wyróżnik projektu, a nie ustaliliśmy jeszcze, jak zapytanie wygląda.

**Do ustalenia:** wygląd zapytania z celem i warunkiem; wygląd odpowiedzi i
odmowy; nazwy polskie czy angielskie (np. `_historia` czy `_history`).

**Odbiór:** notatka 0012 z przykładami zapytania, odpowiedzi i odmowy,
zatwierdzona przez Macieja.

## CD-010

**Format dziennika i jego czytanie** · 🟡 Średnie · po CD-003 i CD-004

**Po co:** dziennik to miejsce, w którym zmiana staje się trwała.

**Wymagania:** rekordy z [sekcji 3](PROJEKT.md#3-co-leży-na-dysku), w tym
identyfikator dziennika i pole „potwierdzone do N”; zatrzymanie na pierwszym
uszkodzeniu i przeszukanie reszty z [sekcji 5](PROJEKT.md#5-start-po-awarii).

**Odbiór:** dziennik ucięty na każdym możliwym bajcie nigdy nie daje fałszywego
rekordu. Rekord ukryty w wartości klucza nie zostaje uznany za prawdziwy.

## CD-011

**Transakcje: cel, warunek, limity, odtwarzanie** · 🔴 Trudne · po CD-007, CD-008, CD-009 i CD-010

**Po co:** tu powstaje główna obietnica „wszystko albo nic”.

**Wymagania:**
- Przebieg z [sekcji 2](PROJEKT.md#2-jak-płynie-zapis), na razie z jedną transakcją
  w grupie.
- Cel, warunek, limity i ustawienie „wymagaj celu”
  ([0004](decisions/0004-cel-i-warunek-w-mvp.md),
  [0007](decisions/0007-cel-w-begin-i-ustawienie-wymagaj-celu.md),
  [0009](decisions/0009-limity-rozmiaru.md)). Odmowa zawsze mówi dlaczego.
- Odtwarzanie dziennika i pełny checkpoint ze skróceniem dziennika. Do CD-012
  baza nie wykrywa jeszcze każdej utraty potwierdzonych danych.
- Dobór momentu checkpointu na podstawie pomiaru, z zapisanym powodem.
- Po błędzie `fsync` baza nie przyjmuje zapisów.
- Tworzenie bazy odmawia, gdy dziennik już istnieje, choćby `data.db` był pusty
  ([decyzja 0014](decisions/0014-uklad-pliku-danych.md)).

**Odbiór:** awaria na każdej operacji dyskowej: potwierdzone zostaje w całości,
niedokończone jest całe albo go nie ma. Dotyczy to też awarii w czasie odtwarzania.

## CD-012

**Znacznik potwierdzenia i odmowa startu** · 🔴 Trudne · po CD-011

**Po co:** baza nie gubi po cichu potwierdzonych danych, gdy zepsuje się dysk
([decyzja 0008](decisions/0008-uszkodzony-dziennik-i-znacznik-potwierdzenia.md)).

**Wymagania:** plik `data.mark` z zapisem w tle; trwały znacznik przed skróceniem
dziennika; reguła P i R z [sekcji 5](PROJEKT.md#5-start-po-awarii).

**Odbiór:** każdy wiersz tabeli z sekcji 5 ma test. Zwykła awaria nigdy nie
powoduje odmowy startu. Zepsuty nowszy superblock po skróceniu dziennika powoduje.

**Z przeglądu CD-011:** dziennik jest dziś wczytywany do pamięci w całości, więc
bardzo powiększony, uszkodzony plik może wyczerpać pamięć. Czytać go po kawałku i
ograniczyć liczbę zmian zbieranych przed `Commit` do limitu transakcji.

## CD-013

**Historia celów** · 🟡 Średnie · po CD-011

**Po co:** odpowiada na pytanie „dlaczego ta wartość jest taka”
([decyzja 0006](decisions/0006-historia-celow-w-bazie.md)).

**Wymagania:** [sekcja 6](PROJEKT.md#6-historia-celów); limit długości historii;
odmowa zapisu pod kluczami historii; pytanie o ostatnią zmianę klucza.

**Odbiór:** po awarii historia jest identyczna jak bez niej. Transakcja z 1000 zmian
ma pełną listę kluczy. Brak wpisu daje jawną odpowiedź.

## CD-014

**Program w terminalu (CLI)** · 🟡 Średnie · po CD-012, CD-013 i CD-029

**Po co:** pierwszy raz można bazy użyć samemu.

**Wymagania:** utworzenie bazy, odczyt, zapis z celem i warunkiem, usunięcie, skan,
historia klucza, sprawdzenie bazy i zmiana ustawień; format z notatki 0012.

**Odbiór:** testy uruchamiają prawdziwy program. Maciej przechodzi krótką instrukcję
krok po kroku i widzi opisane wyniki.

## CD-015

**1000 scenariuszy awarii w CI** · 🔴 Trudne · po CD-012 i CD-013

**Po co:** główny dowód projektu.

**Wymagania:** model i tabela momentów awarii z [sekcji 8](PROJEKT.md#8-jak-to-udowodnimy);
losowe transakcje, awarie i kolejne starty; osobna seria z uszkodzeniami dysku;
raport z liczbą scenariuszy i ziarnami; jedna komenda powtarza dany scenariusz.

**Odbiór:** co najmniej 1000 scenariuszy w CI bez błędu. Raport pokazuje, że każdy
moment z tabeli naprawdę wystąpił.

## CD-016

**Test samych testów** · 🟡 Średnie · po CD-015

**Po co:** „0 błędów” jest dowodem tylko wtedy, gdy testy umieją znaleźć błąd.

**Wymagania:** celowo zepsute wersje silnika, dostępne tylko w testach, m.in. bez
`fsync` przed odpowiedzią, superblock przed stronami, dziennik skrócony za wcześnie,
stare strony oddane za wcześnie, pominięta suma kontrolna.

**Odbiór:** testy wykrywają każdą zepsutą wersję, a raport podaje ziarno.

## CD-017

**Ubijanie procesu na prawdziwym pliku** · 🟡 Średnie · po CD-014

**Po co:** sprawdza prawdziwy program i system, a nie tylko symulację.

**Wymagania:** `kill -9` w losowych momentach zapisu, ponowny start i porównanie z
listą potwierdzonych transakcji.

**Odbiór:** seria ubić na Linuksie i macOS bez utraty danych. Raport mówi wprost, że
ten test nie sprawdza zaniku prądu.

## CD-018

**Benchmark z SQLite i LMDB** · 🟡 Średnie · po CD-016

**Po co:** punkt odniesienia przed przyspieszaniem
([decyzja 0011](decisions/0011-cel-wydajnosci-i-zatwierdzanie-grupowe.md)).

**Wymagania:** te same dane, sprzęt i trwałość zapisu we wszystkich bazach, z
wypisanymi ustawieniami; zatwierdzanie przy 1, 8 i 50 wątkach, odczyty, skan i czas
startu; kilka powtórzeń z rozrzutem.

**Odbiór:** raport z jednej komendy, z miejscami, w których przegrywamy, i ze
wskazaniem, na co baza traci najwięcej czasu.

## CD-019

**Zatwierdzanie grupowe i ponowny pomiar** · 🔴 Trudne · po CD-018

**Po co:** jeden `fsync` dla wielu agentów zatwierdzających naraz.

**Wymagania:** zasady grupowania z
[decyzji 0011](decisions/0011-cel-wydajnosci-i-zatwierdzanie-grupowe.md); model i testy
awarii rozszerzone o wiele wątków i przerwaną grupę; nowe zepsute wersje, np.
odpowiedź przed `fsync` grupy.

**Odbiór:** wszystkie testy z CD-015 i CD-016 przechodzą. Raport porównuje wynik
sprzed i po oraz z SQLite. Jeśli cel nie jest osiągnięty, raport mówi to wprost.

## CD-020

**Decyzja: React czy czysty JavaScript** · 🟢 Łatwe · Maciej + AI

**Po co:** odkładaliśmy ją do odtwarzacza.

**Odbiór:** notatka z decyzją zatwierdzona przez Macieja.

## CD-021

**Dziennik zdarzeń silnika** · 🟡 Średnie · po CD-019

**Po co:** z niego odtwarzacz wie, co działo się w środku
([decyzja 0003](decisions/0003-odtwarzacz-zdarzen-zamiast-wizualizatora-na-zywo.md)).

**Wymagania:** otwarcie transakcji z celem, zapisy dziennika i stron, `fsync`,
potwierdzenia, checkpoint, awaria i kroki startu; opisany format z numerem wersji;
nagranie dowolnego scenariusza z ziarna. Wyłączony nie spowalnia bazy zauważalnie.

**Odbiór:** to samo ziarno daje ten sam plik, a benchmark pokazuje koszt.

## CD-022

**Odtwarzacz awarii na GitHub Pages** · 🔴 Trudne · po CD-020 i CD-021

**Po co:** pokazuje obietnicę także osobie spoza IT.

**Wymagania:** drzewo, strony, cache, dziennik i transakcje z celem krok po kroku, z
przyciskami „dalej” i „wstecz”; prawdziwe nagrania z testów; działa na telefonie i z
klawiatury.

**Odbiór:** test w przeglądarce przechodzi cały scenariusz. Osoba spoza IT rozumie
pokaz w mniej niż minutę (sprawdza Maciej).

## CD-023

**README, demo jedną komendą i nagranie** · 🟡 Średnie · po CD-017 i CD-022

**Po co:** to zobaczy osoba oglądająca portfolio.

**Wymagania:** gwarancje, znane luki, wyniki testów i benchmarku; demo jedną komendą;
nagranie terminala krótsze niż minuta; każde twierdzenie o innych bazach sprawdzone
w źródle i podlinkowane.

**Odbiór:** demo działa na świeżo pobranym repo, a wszystkie liczby w README
pochodzą z raportów.

## CD-024

**Ścisłe CI dla pracy agentów** · 🟡 Średnie · po CD-001

**Po co:** kod piszą agenci, więc sprawdzanie nie może polegać na ich słowie.

**Wymagania:**
- Ścisłe reguły dla całego kodu: bez wywracania programu, gubienia błędów, cichego
  przepełnienia i niewyjaśnionych wyjątków.
- Testy na Linuksie i macOS, pokrycie co najmniej 90% linii i sprawdzenie, czy
  testy łapią celowo zepsuty kod.
- Kontrola cudzych bibliotek, spójności dokumentów i samych workflow.

Workflow `Strażnik` i wymóg etykiety `zgoda-macieja` zostały usunięte w `c9cfea1`.

**Odbiór:** każda reguła zostaje sprawdzona celową usterką. `CI OK` jest zielone.

## CD-025

**Walidacja nazw plików w bramce dyskowej** · 🟢 Łatwe · po CD-003

**Po co:** `RealFs` i `SimDisk` muszą tak samo odrzucać niepoprawne nazwy plików
([#11](https://github.com/MoviaQ/crashdb/issues/11)).

**Wymagania:**
- W `validate_file_name` odrzucać nazwy zawierające `/` albo bajt `\0`, zanim
  zadziała `Path::components()` (który pomija końcowe `/` i `/.`).
- Testy dla `"data.db/"`, `"data.db/."` i `"a\0b"` na `RealFs` i `SimDisk`.

**Odbiór:** obie bramki zwracają `InvalidInput` dla tych nazw; `scripts/check.sh`
i `CI OK` zielone.

## CD-026

**Uszczelnienie bramki CI i filtra macOS** · 🟢 Łatwe · po CD-024

**Po co:** reguły w CI nie mogą przepuszczać obejść bramki dyskowej ani pomijać
testów macOS przy zmianach platformowych
([#12](https://github.com/MoviaQ/crashdb/issues/12),
[#13](https://github.com/MoviaQ/crashdb/issues/13)).

**Wymagania:**
- W `scripts/check-disk-gate.sh` wykrywać spacje wokół `::` (np. `std :: fs`,
  `use std :: { fs };`, `fs :: read`) oraz importy `use ...::fs;` bez końcowego `::`.
- Bezpieczna iteracja po plikach w `check-disk-gate.sh` (odporna na spacje w nazwie).
- Nowe przypadki negatywne w `scripts/test-check-disk-gate.sh`.
- W `.github/workflows/ci.yml` rozszerzyć filtr `czy-macos` o
  `crates/crashdb/src/disk/.*` i `(^|/)Cargo\.toml`.

**Odbiór:** testy bramki wykrywają oba obejścia; `scripts/check.sh` i `CI OK` zielone.

## CD-027

**Ścisły warunek separatora w `Tree::check`** · 🟢 Łatwe · po CD-005

**Po co:** uszkodzona strona wewnętrzna z separatorem równym dolnej granicy
poddrzewa ma być zgłaszana od razu, a nie dopiero na pustym liściu
([#14](https://github.com/MoviaQ/crashdb/issues/14)).

**Wymagania:**
- W `check_node` (`crates/crashdb/src/tree.rs`) wymagać dla `PageType::Internal`,
  aby `*key > subtree.lower` (ściśle większe).
- Test wykrywający taki błąd na stronie wewnętrznej.

**Odbiór:** `Tree::check` wskazuje stronę wewnętrzną; `scripts/check.sh` i
`CI OK` zielone.

## CD-028

**Aktualizacja `README.md` i karty CD-024** · 🟢 Łatwe · po CD-005

**Po co:** dokumentacja ma odpowiadać aktualnemu stanowi `main`
([#15](https://github.com/MoviaQ/crashdb/issues/15)).

**Wymagania:**
- Zaktualizować sekcję `Status` w `README.md` (następne: CD-006 i CD-010).
- W karcie CD-024 (`docs/tasks.md`) poprawić nieaktualną wzmiankę o etykiecie
  `zgoda-macieja` (usuniętej w `c9cfea1`).

**Odbiór:** `python3 scripts/check_repo.py` zwraca 0 błędów.

## CD-029

**Blokada pliku bazy** · 🟡 Średnie · po CD-006

**Po co:** dwa programy, które otworzą tę samą bazę naraz, mogą nadpisać sobie dane
([decyzja 0014](decisions/0014-uklad-pliku-danych.md)).

**Wymagania:**
- Utworzenie i otwarcie bazy zakłada wyłączną blokadę przed pierwszym odczytem i
  zapisem pliku, np. przez `File::try_lock`. Trzyma ją do zamknięcia bazy.
- Gdy blokadę ma ktoś inny, próba od razu kończy się błędem, który mówi, że baza jest
  już otwarta. Niczego nie zapisuje.
- Blokada przechodzi przez bramkę dyskową. Udawany dysk też ją ma i zwalnia ją po
  awarii.

**Odbiór:** drugie otwarcie i drugie utworzenie są odrzucane na udawanym dysku i na
prawdziwym pliku, także z osobnego procesu. Po zamknięciu bazy i po `kill -9` baza
otwiera się od razu. Testy działają na Linuksie i macOS.

## CD-030

**Przetłumaczenie repozytorium na angielski** · 🟡 Średnie · po CD-029

**Po co:** projekt jest międzynarodowy
([decyzja 0012](decisions/0012-agent-request-format.md)).

**Wymagania:** README, dokumenty, `AGENTS.md`, tablica i karty, komentarze,
komunikaty błędów, opisy pakietów, nazwy i komunikaty testów, skrypty i CI.
Bez zmian w działaniu i formacie na dysku.

**Odbiór:** `scripts/check.sh` przechodzi, a wyszukanie polskich liter i przegląd
nie znajdują polskiego tekstu. `reports/` można usunąć albo przetłumaczyć.
