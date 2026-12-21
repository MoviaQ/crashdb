# 0005: Zapis stron metodą copy-on-write

Data: 2026-12-20 · Status: przyjęta

## Kontekst

Awaria może przerwać zapis strony w połowie: strona jest wtedy częściowo stara,
częściowo nowa. Odtwarzanie operacji z WAL nie naprawi takiej strony, bo
zakłada spójne drzewo z ostatniego checkpointu. Trzeba wybrać, jak strony
trafiają na dysk, żeby obietnica projektu („zatwierdzone dane przetrwają
ubicie procesu w dowolnym momencie”) była prawdziwa.

Warianty sprawdzono symulacją: wstawienie klucza do pełnego liścia (podział
strony) i awaria w każdym kroku checkpointu, także w połowie zapisu strony.
Strona z porównaniem: `reports/zapis-stron.html`.

## Rozważane

1. **Copy-on-write** (LMDB, bbolt). Zmienione strony trafiają na nowe miejsca,
   stare zostają nietknięte. Na końcu checkpointu superblock przełącza korzeń.
2. **Zapis w miejscu bez ochrony.** W symulacji awaria w trakcie zapisu stron
   psuje drzewo. Odpada.
3. **Zapis w miejscu z brudnopisem** (double-write, MySQL/InnoDB). Każda
   strona najpierw do brudnopisu, potem w miejsce oryginału. Po awarii
   zepsutą stronę odtwarza się z brudnopisu.
4. **Pełne obrazy stron w WAL** (PostgreSQL). Przed pierwszą zmianą strony po
   checkpoincie jej kopia trafia do WAL.

Warianty 1, 3 i 4 przeszły symulację awarii w każdym kroku. Różnią się kosztem
i prostotą, nie bezpieczeństwem.

## Decyzja

Wariant 1, copy-on-write.

Zasady:

- Strona używana przez zapisany superblock nigdy nie jest nadpisywana.
  Zmiana liścia przepisuje ścieżkę od liścia do korzenia na nowe strony.
- Dwa superblocki używane na zmianę, każdy z numerem generacji, LSN
  ostatniego checkpointu i CRC. Po awarii wybierany jest poprawny z wyższą
  generacją. Przerwany zapis superblocku psuje tylko ten jeden; drugi wskazuje
  poprzednią, całą wersję drzewa.
- Kolejność checkpointu: nowe strony → `fsync` → superblock → `fsync` →
  skrócenie WAL → zwolnienie starych stron. Stare strony wracają do puli
  dopiero, gdy nowy superblock jest trwały.
- Strona wyparta z cache'u przed checkpointem też trafia na nowe miejsce,
  nigdy na stronę z zapisanej wersji.
- WAL zostaje: zatwierdzenie to jeden dopisany rekord i `fsync`, a
  przepisywanie stron odbywa się zbiorczo w checkpoincie.

## Dlaczego

- Najłatwiej udowodnić poprawność: stara wersja zawsze leży cała, więc nie ma
  osobnej procedury naprawiania zepsutych stron. Mniej miejsc na błąd i mniej
  do przetestowania.
- Koszt zapisu jest porównywalny z brudnopisem. Szacunek (nie pomiar), przy
  drzewie o około 3 poziomach: 1 zmiana to ok. 3 strony przy copy-on-write
  i 2 przy brudnopisie; 100 zmian w różnych liściach to ok. 100–130 stron
  przy copy-on-write i 200 przy brudnopisie, bo strony wyżej w drzewie są
  wspólne. Zatwierdzenie transakcji kosztuje tyle samo w obu.
- Stare wersje drzewa zostają na dysku, co jest podstawą trybu podglądu z
  odnogami w wersji 2 (decyzja 0004).

## Koszt i ograniczenia

- Trzeba śledzić wolne strony; bez tego plik danych tylko rośnie.
- Plik może się fragmentować (strony drzewa rozrzucone po pliku).
- Koszty z tabeli to szacunki z budowy drzewa. Zmierzymy je na udawanym dysku
  (decyzja 0002), gdy powstanie silnik.
- Symulacja zakłada, że zakończony zapis jest trwały. Błąd kolejności `fsync`
  sprawdzą dopiero testy na udawanym dysku.
