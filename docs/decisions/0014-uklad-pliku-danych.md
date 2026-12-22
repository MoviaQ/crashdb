# 0014: Układ pliku danych i tworzenie bazy

Data: 2026-12-22 · Status: przyjęta

## Kontekst

`docs/PROJEKT.md` mówi, że `data.db` ma dwa superblocki i strony, ale nie mówi,
gdzie leżą, jak rozpoznać przerwane tworzenie bazy ani co zrobić po błędzie `fsync`
superblocku. CD-006 musi to ustalić, bo pierwszy raz zapisuje plik.

## Decyzja

1. **Miejsca w pliku.** Plik dzieli się na miejsca po 4 KB. Miejsca 0 i 1 to
   superblocki, a strona `N` leży w miejscu `N` (od 2). „Liczba stron” w superblocku
   to liczba wszystkich miejsc, razem z superblockami.
2. **Który superblock.** Generacja nieparzysta leży w miejscu 0, parzysta w 1.
   Nowy zawsze zastępuje więc starszy.
3. **Tworzenie bazy.** Pusty liść i superblock generacji 1, `fsync`, superblock
   generacji 2, `fsync`. Baza istnieje dopiero od drugiego superblocku.
4. **Przerwane tworzenie.** Gdy drugi superblock jest pusty
   albo zapisany tylko w części, a plik ma najwyżej 3
   miejsca i żadnych cudzych danych, otwarcie odmawia z komunikatem „tworzenie
   zostało przerwane”. Dokończyć może je tylko jawne utworzenie bazy, nigdy samo
   otwarcie.
5. **Otwarcie zapisuje wybrany superblock jeszcze raz** i robi `fsync`. Po nieudanym
   `fsync` system może pokazywać superblock, którego na dysku nie ma. Bez tego kroku
   następny checkpoint zniszczyłby jedyny trwały.
6. **Błąd checkpointu.** Po błędzie zapisu stron można go powtórzyć. Po błędzie zapisu
   superblocku nie wiadomo, która wersja leży na dysku, więc następne checkpointy są
   odrzucane do ponownego otwarcia bazy.

Poprawki z decyzji 0013 leżą w jednej mapie dla całego drzewa, a nie w osobnej przy
każdej stronie. Zmiany jednej strony to zakres kluczy w tej mapie. Wynik jest ten sam,
a kod prostszy.

## Koszt i ograniczenia

- Otwarcie bazy zapisuje do pliku, więc nie działa na nośniku tylko do odczytu.
- Plik nie maleje; wolne miejsca są używane ponownie.
- Plik wyzerowany w całości lub skrócony do zera wygląda jak przerwane tworzenie.
  Gdy powstanie dziennik (CD-011), tworzenie musi odmówić, jeśli dziennik istnieje.
- Gdy zepsuje się najnowszy superblock, baza otwiera poprzednią wersję i sama tego
  nie zgłasza, bo wygląda to tak samo jak przerwany checkpoint. Utratę wykryje dopiero
  znacznik potwierdzenia (CD-012).
- Nie ma jeszcze blokady przed otwarciem jednej bazy przez dwa programy naraz; doda ją
  CD-029, przed pierwszym użyciem bazy z terminala (CD-014).
