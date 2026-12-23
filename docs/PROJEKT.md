# Dokument projektu crashdb

Data: 2026-12-21 · Status: zatwierdzony przez Macieja

Dokument mówi, co baza obiecuje, jak tej obietnicy dotrzymuje i jak to
udowodnimy. Powody wyborów są w `docs/decisions/`, a etapy w `docs/PLAN.md`.

## 1. Co obiecujemy

1. **Zatwierdzone zostaje.** Gdy baza odpowie „zatwierdzone”, zmiana przetrwa
   ubicie programu i zanik prądu.
2. **Wszystko albo nic.** Po awarii transakcja jest widoczna w całości albo
   wcale.
3. **Uszkodzenie nie jest ukrywane.** Gdy baza wykryje, że dysk zepsuł
   potwierdzone dane, mówi o tym, zamiast po cichu oddać złe.

**Czego nie obiecujemy:**

- Odzyskania danych po zepsuciu dysku. Wykrywamy to, ale nie mamy drugiej kopii.
- Ochrony przed dyskiem, który twierdzi, że zapisał, a nie zapisał.
- Wykrycia każdego uszkodzenia. Znane luki opisuje sekcja 5.
- Że odpowiedź zawsze dotrze. Jeśli awaria nastąpi tuż przed odpowiedzią,
  transakcja mogła zostać zapisana, choć klient o tym nie wie. Powinien wtedy
  sprawdzić stan albo ponowić zapis z warunkiem.

## 2. Jak płynie zapis

1. Agent otwiera transakcję i podaje **cel**, np. „obniżka świąteczna”. Celu nie
   da się potem zmienić. Silnik od razu zgłasza go do dziennika zdarzeń, z
   którego korzysta odtwarzacz.
2. Agent zgłasza zmiany. Mogą mieć **warunek**: „tylko jeśli cena to 69”.
   Zmiany czekają w pamięci.
3. Przy zatwierdzaniu baza sprawdza warunki. Jeden niespełniony odrzuca całą
   transakcję. Potem dopisuje do dziennika `Begin` z celem, wszystkie zmiany i
   `Commit` z czasem.
4. `fsync`, czyli polecenie „zapisz naprawdę na dysk”. Transakcje zatwierdzane w
   tym samym czasie tworzą grupę i dzielą jeden `fsync`.
5. Baza odpowiada „zatwierdzone” wszystkim transakcjom z grupy.
6. Zmiany i wpis historii trafiają do drzewa w pamięci jako poprawki czekające obok
   stron ([decyzja 0013](decisions/0013-zamrozona-strona-i-poprawki.md)),
   a w tle zapisuje się znacznik „potwierdzone do N”.
7. Co jakiś czas **checkpoint** przenosi zmiany z pamięci do pliku danych.

Odczyty widzą tylko ostatni zatwierdzony stan.

Otwartych może być wiele transakcji, ale zatwierdzane są po kolei. Warunek widzi
wszystkie wcześniejsze, także z tej samej grupy. Zapis bez warunku może nadpisać
zmianę innego agenta. Kolejna grupa trafia do dziennika dopiero po udanym `fsync`
poprzedniej. Gdy `fsync` dziennika zwróci błąd, baza przestaje
przyjmować zapisy.

Wygląd zapytań, odpowiedzi i odmów oraz angielski jako język projektu:
[decyzja 0012](decisions/0012-agent-request-format.md).

## 3. Co leży na dysku

| Plik | Zawartość |
|---|---|
| `data.db` | Dwa superblocki (zakładki) i strony drzewa po 4 KB |
| `data.wal` | Dziennik zmian od ostatniego checkpointu |
| `data.mark` | Znacznik „potwierdzone do transakcji N”, dwie kopie ([decyzja 0018](decisions/0018-confirmation-mark-format.md)) |

**Strona** ma typ, własny numer, liczbę wpisów, generację i sumę kontrolną.
Numer pozwala wykryć stronę zapisaną w złym miejscu. Wspólny początek kluczy jest
na stronie zapisany raz, a za nim leżą ciasno wpisy w kolejności kluczy. Dokładny
układ: [decyzja 0013](decisions/0013-zamrozona-strona-i-poprawki.md). Miejsca stron i
superblocków w pliku: [decyzja 0014](decisions/0014-uklad-pliku-danych.md).

**Superblock** ma wersję formatu, generację, numer strony głównej, liczbę stron,
numer ostatniej transakcji objętej checkpointem, jej pozycję w dzienniku (LSN),
ustawienia bazy, losowy identyfikator bieżącego dziennika i sumę kontrolną.

**Rekord dziennika** ma długość, kolejny numer (LSN), numer transakcji, typ,
treść i sumę kontrolną. Do sumy wliczany jest identyfikator dziennika z
superblocku. Dzięki temu baza nie pomyli rekordu ze starym dziennikiem ani z
wartością, którą ktoś spreparował tak, by wyglądała jak rekord. Dokładny układ:
[decyzja 0016](decisions/0016-format-dziennika.md).

| Typ rekordu | Treść |
|---|---|
| `Begin` | cel (może być pusty, jeśli ustawienia na to pozwalają) i pole „potwierdzone do N” |
| `Put` | klucz i wartość |
| `Delete` | klucz |
| `Commit` | czas zatwierdzenia i liczba zmian w transakcji |

**Limity:** klucz 128 bajtów, wartość 1 KB, transakcja 1000 zmian, cel
500 znaków i 1000 bajtów. Przekroczenie to odmowa z wyjaśnieniem.

**Ustawienia:** „wymagaj celu” oraz długość historii (domyślnie 100 000
transakcji). Zmienia je człowiek osobną komendą przy zamkniętej bazie, nie agent
zapytaniem.

## 4. Checkpoint

Checkpoint odbywa się tylko między grupami transakcji.

1. Złóż każdą stronę z poprawkami od nowa i zapisz zmienione strony w nowych
   miejscach. Starych nie ruszaj.
2. `fsync` pliku danych.
3. Zapisz superblock w miejscu starszego z dwóch, z nowym identyfikatorem
   dziennika.
4. `fsync`.
5. Upewnij się, że znacznik jest na dysku, a potem skróć dziennik i zrób jego
   `fsync`.
6. Oddaj stare strony do ponownego użycia.

Do końca kroku 4 obowiązuje stara wersja drzewa i pełny dziennik. Od tej chwili
obowiązuje nowa wersja. Nie ma momentu, w którym brakuje obu.

## 5. Start po awarii

1. Wybierz poprawny superblock z wyższą generacją. Gdy oba są zepsute, odmów
   startu.
2. Przejdź całe drzewo i sprawdź sumy kontrolne stron. Strony, do których drzewo
   nie prowadzi, są wolne. Odmów startu, gdy strona drzewa jest zepsuta albo ma
   generację nowszą niż superblock (czyli ktoś ją już nadpisał).
3. Wykonuj transakcje z dziennika po kolei, aż do pierwszego uszkodzonego
   rekordu. Za nim niczego już nie wykonuj, ale **przeszukaj resztę bajt po
   bajcie**, czy nie ma tam poprawnych rekordów. Zapisana w zepsutym rekordzie
   długość też może być błędna, więc nie wolno jej ufać.
4. Ustal **R**, czyli ostatnią transakcję, którą mamy (z checkpointu albo z
   dziennika), i **P**, czyli ostatnią, o której wiemy, że była potwierdzona.
   P to większa z dwóch liczb: znacznik albo najwyższe pole „potwierdzone do N”
   znalezione w dzienniku.
5. **Jeśli P jest większe niż R, zginęły potwierdzone dane: odmów startu** i
   powiedz, których transakcji brakuje.
6. W przeciwnym razie zrób checkpoint, wyczyść dziennik i zacznij pracę.

Przykład: baza odzyskała transakcje do 56, rekord 57 jest uszkodzony.

| Co widać | P | Wynik |
|---|---|---|
| Znacznik 56, nic po 57 | 56 | Zwykła awaria, start bez 57 |
| Znacznik 57 | 57 | Zginęła potwierdzona 57, odmowa |
| Znacznik 56, dalej jest 58 z polem „potwierdzone do 57” | 57 | Zginęła potwierdzona 57, odmowa |
| Znacznik 56, dalej jest 58 z polem „potwierdzone do 56” | 56 | Przerwana grupa, start bez 57 i 58 |

**Znane luki:**

- Prąd zniknie do około sekundy po zatwierdzeniu, zanim zapisze się znacznik, i
  dysk zepsuje akurat ostatnią transakcję.
- Uszkodzi się znacznik, a razem z nim ostatnia transakcja albo nowszy
  superblock.
- Znacznik nie zdążył się zapisać, a uszkodzą się naraz potwierdzona transakcja i
  `Begin` następnych, które by na nią wskazywały.

Zepsuty znacznik nie blokuje startu, ale baza to zgłasza.

## 6. Historia celów

- `_history/<numer>/0000` zawiera czas i cel, a `_history/<numer>/0001` i
  kolejne po jednym zmienionym kluczu. Wpis `0000` ma też numer wersji formatu,
  więc wartości „przed → po” dojdą w wersji 2 jako osobne wpisy. Numer ma stałą
  długość, żeby wpisy leżały po kolei.
- Baza tworzy historię sama z rekordów `Begin`, zmian i `Commit`. Po awarii
  odtwarza więc dokładnie te same wpisy.
- Agent może historię czytać, ale nie może jej zmieniać.
- Cel jest pokazywany jako „cel podany przez agenta”, bo to deklaracja.
- Transakcja bez celu nie ma wpisu `0000`, ale zostawia pod
  `_history/<numer>/0001` i kolejnymi znaczniki zmienionych kluczy, żeby pytanie
  o nie nie przypisało ich do starszego celu. Zapytana o klucz bez wpisu (także
  zmieniony bez celu), baza mówi, że zmiana jest starsza niż historia albo
  została zrobiona bez celu.

## 7. Usuwanie

Usunięcie czeka w pamięci jako poprawka, a składanie strony w checkpoincie wyjmuje
z niej wpis. Znacznik „usunięte” nigdy nie trafia do pliku danych. Gdy strona liścia zrobi się pusta, znika z
drzewa i wraca do puli wolnych. Stron zapełnionych częściowo nie łączymy, więc
strona wewnętrzna może mieć jednego potomka. Strona główna z jednym potomkiem
ustępuje mu miejsca ([decyzja 0015](decisions/0015-strona-wewnetrzna-z-jednym-potomkiem.md)).

## 8. Jak to udowodnimy

**Udawany dysk.** Silnik sięga po dysk tylko przez jedną bramkę. W testach stoi
za nią udawany dysk, który przy awarii gubi zapisy bez `fsync`, ucina je w
połowie i zmienia ich kolejność. Potrafi też zwrócić błąd i zepsuć dane już
zapisane. Każdy scenariusz da się powtórzyć z jednej liczby (ziarna).

**Model.** Obok bazy test prowadzi zwykłą listę „co powinno być w środku”. Po
każdej awarii stan bazy, razem z historią, musi być równy stanowi po wszystkich
potwierdzonych transakcjach. Wolno mu zawierać dodatkowo tylko początek grupy,
która była w trakcie zatwierdzania: po kolei i bez dziur.

| Moment awarii | Co musi być po starcie |
|---|---|
| Tworzenie nowej bazy | Pusta baza albo jej brak, nigdy połowa |
| Zmiany jeszcze w pamięci | Transakcji nie ma |
| W trakcie zapisu dziennika lub przed końcem `fsync` | Transakcja jest cała albo jej nie ma |
| Po `fsync`, przed odpowiedzią | Transakcja jest cała |
| Po odpowiedzi, przed znacznikiem | Transakcja jest cała |
| W połowie zapisu znacznika | Nic nie ginie, baza startuje |
| Checkpoint: zapis stron | Stare drzewo i dziennik dają pełny stan |
| Checkpoint: w połowie superblocku | Drugi superblock i dziennik dają pełny stan |
| Checkpoint: przed skróceniem dziennika lub w trakcie | Pełny stan, nic nie wykonuje się dwa razy |
| Podczas odzyskiwania | Kolejny start daje ten sam wynik |

Osobne testy psują potwierdzone dane, w tym nowszy superblock po skróceniu
dziennika, i sprawdzają, że baza odmawia startu.

**Test samych testów.** Celowo psujemy silnik, np. usuwamy `fsync` przed
odpowiedzią albo zamieniamy kroki 2 i 3 checkpointu. Testy muszą to wykryć. Bez
tego „0 błędów” mogłoby znaczyć, że testy niczego nie sprawdzają.

**Prawdziwy dysk.** Na końcu dochodzi mały test ubijania procesu na prawdziwym
pliku. Na macOS używamy `F_FULLFSYNC`, bo zwykły `fsync` nie gwarantuje tam
zapisu na nośnik.

Wyniki (liczba scenariuszy, ziarna, błędy) powstają w CI i trafiają do README.

**Szybkość.** Cel: przy wielu agentach naraz zatwierdzać małe transakcje szybciej
niż SQLite, przy tej samej trwałości. Wyniki dla jednego agenta i odczytów
pokazujemy obok SQLite i LMDB, także przegrane. Przyspieszamy dopiero po
testach awarii, które muszą przejść ponownie.

## 9. Zmiany względem pierwszego planu

Wyszły przy składaniu decyzji w całość. Zatwierdzone 2026-12-21 jako decyzja
0010:

1. **Usuwanie od razu.** Plan zakładał znaczniki „usunięte” i okresową
   przebudowę drzewa. Historia usuwa jednak stare wpisy przy niemal każdej
   transakcji, więc śmieci rosłyby bez przerwy. Usuwanie musi też powstać
   wcześniej: przed historią celów, a nie w etapie 5.
2. **Do dziennika trafiają tylko transakcje zatwierdzane.** Porzucona nie
   zostawia w nim śladu, więc rekordy `Abort` i `Checkpoint` są zbędne. Cel
   porzuconej transakcji odtwarzacz zna z dziennika zdarzeń.
3. **Każdy start sprawdza całe drzewo i kończy się checkpointem.** Nie trzeba
   trzymać listy wolnych stron i od razu widać uszkodzenia. Koszt: start trwa
   tym dłużej, im większa baza.
4. **Identyfikator dziennika** chroni przed pomyleniem rekordów, a **znacznik
   zapisany przed skróceniem dziennika** pozwala wykryć zepsuty superblock.
5. **Ustawienia leżą w superblocku** i zmienia się je przy zamkniętej bazie.
6. **Test samych testów** z sekcji 8. To nowa część zakresu.

## 10. Co może poczekać

- Kiedy robić checkpoint: po 4 MiB dziennika ([decyzja 0017](decisions/0017-checkpoint-and-journal-lifecycle.md)).
- React czy czysty JavaScript: przed odtwarzaczem.

Żadna z tych spraw nie blokuje udawanego dysku, od którego zaczynamy.
