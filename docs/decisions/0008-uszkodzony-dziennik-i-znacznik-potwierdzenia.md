# 0008: Uszkodzony dziennik i znacznik potwierdzenia

Data: 2026-12-21 · Status: przyjęta

## Kontekst

Przy starcie baza może znaleźć w WAL uszkodzony rekord. Przyczyny są dwie:

- **Zwykła awaria** w trakcie zapisu ostatniej transakcji. Nikt nie dostał
  odpowiedzi „zatwierdzone”, więc wolno ją pominąć.
- **Zepsuty dysk.** Uszkodziła się transakcja już potwierdzona. Ciche
  pominięcie złamałoby obietnicę projektu.

## Rozważane

Zachowanie przy starcie:

- **A.** Zawsze pomiń resztę dziennika i wystartuj. Może po cichu zgubić
  potwierdzone dane.
- **B.** Rozróżniaj oba przypadki.
- **C.** Zawsze odmawiaj. Baza nie wstaje sama po zwykłym zaniku prądu.

Sam dziennik nie wystarcza, gdy uszkodzona jest **ostatnia** transakcja: oba
przypadki wyglądają tak samo. Stąd znacznik „potwierdzone do N”, zapisywany:

1. przed odpowiedzią „zatwierdzone”: drugi `fsync` na transakcję, zatwierdzanie
   około dwa razy wolniejsze (szacunek),
2. po odpowiedzi, w tle.

## Decyzja

Zachowanie B ze znacznikiem zapisywanym w tle.

- Kolejna transakcja trafia do WAL dopiero po udanym `fsync` poprzedniej.
  (Decyzja 0011: to samo dotyczy całych grup transakcji.)
- Po udanym `fsync` transakcji N silnik zapisuje w osobnym pliku `data.mark`
  „potwierdzone do N”. Plik ma dwie kopie z CRC, zapisywane na zmianę. Jego
  `fsync` idzie w tle, najpóźniej po około sekundzie, oraz przy zamknięciu bazy.
- Odczyt WAL kończy się na pierwszym uszkodzonym rekordzie. Baza **odmawia
  startu** i mówi, co jest uszkodzone, gdy:
  - za uszkodzeniem leży poprawny rekord późniejszej transakcji (decyzja 0011:
    którego pole „potwierdzone do N” obejmuje brakującą transakcję), albo
  - znacznik wskazuje transakcję nowszą niż ostatnia odzyskana z WAL lub
    objęta checkpointem.
- W pozostałych przypadkach baza pomija niedokończoną końcówkę, usuwa ją z WAL
  (`fsync`) i startuje.
- Brak lub uszkodzenie znacznika nie blokuje startu, ale baza to zgłasza.
- Po błędzie `fsync` dziennika silnik przestaje przyjmować zapisy.

## Dlaczego

- Znacznik powstaje dopiero po `fsync` transakcji, więc zwykła awaria nigdy nie
  wywoła fałszywej odmowy startu.
- Wykrywa też dziennik, którego koniec po prostu zniknął.
- Osobny plik zmniejsza ryzyko, że jedno uszkodzone miejsce zniszczy rekord
  i znacznik naraz.
- Zapis w tle nie wydłuża zatwierdzania.

## Koszt i ograniczenia

- Luka: w ciągu około sekundy od zatwierdzenia zniknie prąd i dysk zepsuje
  akurat ostatni rekord. Baza uzna to za zwykłą awarię.
- Znacznik wykrywa utratę danych, ale ich nie odzyskuje. Do tego potrzebna jest
  druga kopia, najlepiej na innym dysku (poza MVP).
- Jednoczesne uszkodzenie rekordu i znacznika pozostaje niewykryte.
- Udawany dysk (decyzja 0002) musi umieć także zepsuć dane już zapisane, nie
  tylko zgubić niezsynchronizowane.
