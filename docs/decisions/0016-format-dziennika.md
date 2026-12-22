# 0016: Format dziennika i jego czytanie

Data: 2026-12-22 · Status: propozycja, czeka na zatwierdzenie przez Macieja

## Kontekst

[`docs/PROJEKT.md`](../PROJEKT.md) mówi, jakie pola ma rekord dziennika i jak
baza ma czytać dziennik po uszkodzeniu, ale nie podaje układu bajtów. CD-010
pierwszy raz zapisuje format `data.wal`, a CD-011 będzie go dopisywać i
wykonywać z niego transakcje. Bez ustalonego układu każda zmiana formatu
łamałaby pliki zapisane wcześniej.

Dokument projektu ustala już: typy `Begin`, `Put`, `Delete` i `Commit`, limity
z decyzji 0009, pole „potwierdzone do N” w `Begin` (decyzja 0011), sumę
kontrolną obejmującą identyfikator dziennika z superblocku oraz zasadę
„zatrzymaj się na pierwszym uszkodzeniu i przeszukaj resztę bajt po bajcie”.

## Rozważane

1. **Rekordy bez znacznika i bez pozycji w sumie kontrolnej.** Najprostsze, ale
   rekord skopiowany do wartości klucza wygląda tak samo jak prawdziwy, a skan
   po uszkodzeniu nie ma jak odróżnić śmieci od początku rekordu.
2. **Rekordy z magicznym znacznikiem, długością i sumą kontrolną obejmującą
   identyfikator dziennika oraz pozycję rekordu w pliku.** Skan bajt po bajcie
   szuka znacznika i sprawdza sumę. Pozycja wiąże rekord z miejscem, więc
   skopiowane bajty w wartości klucza nie przechodzą weryfikacji.
3. **Indeks offsetów rekordów w osobnym pliku.** Szybsze szukanie po
   uszkodzeniu, ale trzeci plik do utrzymywania i dodatkowe ryzyko rozjechania
   się z dziennikiem.

Wybrany wariant 2.

## Decyzja

### Plik i nagłówek rekordu

`data.wal` to ciąg rekordów leżących jeden za drugim od pozycji 0, bez nagłówka
pliku. Wszystkie liczby są little-endian. Nagłówek rekordu ma 32 bajty:

| Pozycja | Rozmiar | Pole |
|---|---|---|
| `0..4` | 4 B | magic `CRWL` |
| `4..8` | 4 B | całkowita długość rekordu (`u32`), razem z nagłówkiem i sumą |
| `8..16` | 8 B | numer następny w kolejności (LSN, `u64`) |
| `16..24` | 8 B | numer transakcji (`u64`) |
| `24` | 1 B | typ: `1` = `Begin`, `2` = `Put`, `3` = `Delete`, `4` = `Commit` |
| `25..32` | 7 B | zarezerwowane, muszą być zerami |

Długość rekordu musi mieścić się w granicach `36..=1192` B. Rekord dłuższy niż
pozwalają limity (decyzja 0009) jest traktowany jako uszkodzony.

### Treść rekordu

- `Begin`: `confirmed_through` (`u64`), długość celu (`u16`), cel w UTF-8.
  Cel może być pusty; o jego obowiązkowości decyduje ustawienie bazy, a nie
  format rekordu.
- `Put`: długość klucza (`u16`), długość wartości (`u16`), klucz, wartość.
- `Delete`: długość klucza (`u16`), klucz.
- `Commit`: czas zatwierdzenia (`u64`, sekundy uniksowe), liczba zmian (`u32`).

Limity sprawdzane przy zapisie i odczycie: klucz 128 B, wartość 1 KB, cel
500 znaków i 1000 B UTF-8, liczba zmian w transakcji 1000.

### Suma kontrolna

Na końcu rekordu leżą 4 bajty CRC32C obliczone z:

1. `wal_id` z superblocku (16 B),
2. pozycji rekordu w pliku (`u64`, little-endian),
3. wszystkich bajtów rekordu przed sumą (nagłówek i treść).

Identyfikator dziennika odrzuca rekordy ze starego dziennika po checkpoincie
i spreparowaną wartość bez znajomości bieżącego identyfikatora. Pozycja odrzuca
rekord skopiowany w inne miejsce pliku, na przykład do wartości klucza.
`wal_id` leży jawnie w superblocku, więc chroni przed przypadkowymi lub
skopiowanymi bajtami, a nie przed kimś, kto może dowolnie zmieniać pliki na
dysku.

### Czytanie

1. Rekordy są czytane od pozycji 0 po kolei, skacząc o ich długość. Numer LSN
   musi rosnąć o 1; pierwszy rekord może mieć dowolny LSN (po skróceniu
   dziennika zaczyna się od `checkpoint_lsn + 1`, a nie od 1). Po
   `u64::MAX` nie ma już następnego numeru, więc kolejny rekord jest
   uszkodzeniem.
2. Czytanie kończy się bez uszkodzenia, gdy plik jest pusty albo kończy się
   dokładnie na granicy rekordu.
3. Pierwszy rekord uszkodzony, ucięty, z niezgodną sumą albo z nieoczekiwanym
   LSN zatrzymuje czytanie. Czytnik zapisuje jego pozycję i przyczynę.
4. Reszta pliku za tym miejscem jest przeszukiwana bajt po bajcie. Poprawny
   rekord jest uznawany tylko wtedy, gdy ma bieżący `wal_id`, sumę zgodną z
   pozycją i LSN większy niż ostatni poprawny. Po znalezieniu czytnik przeskakuje
   jego całą długość, więc nie skanuje treści ani wartości znalezionego rekordu.
5. Rekordy znalezione po uszkodzeniu nie są wykonywane (to rola CD-011), ale są
   zwracane razem z najwyższym polem „potwierdzone do N” ze wszystkich
   poprawnych rekordów. Na tej podstawie CD-012 policzy P i odmówi startu, gdy
   P > R.

### Dlaczego

- Układ jest ciasny: klucz i wartość leżą bez zbędnych pól, a długość wynika
  z nagłówka i treści.
- Sama obecność znacznika i sumy kontrolnej wystarcza do wiarygodnego skanu
  bajt po bajcie po uszkodzeniu, nawet gdy zepsuta długość każe przeskoczyć za
  daleko.
- Pozycja w sumie kontrolnej nie jest kosztowna, a zamyka najprostszy sposób
  ukrycia fałszywego rekordu w wartości klucza.

## Koszt i ograniczenia

- Pierwszy odczyt wczytuje cały plik dziennika do pamięci. Przy bardzo dużym
  dzienniku CD-011 może czytać go porcjami bez zmiany formatu.
- Rekord skrócony w środku pliku (nie na końcu) zatrzymuje wykonanie transakcji;
  dalsze poprawne rekordy są raportowane, ale nie są wykonywane.
- Pozycja w sumie kontrolnej zakłada, że dziennik zawsze zaczyna się od pozycji
  0 i nie jest przesuwany w pliku. Skracanie dziennika jest skracaniem do zera
  przy nowym `wal_id`.
- Wersja formatu bazy zostaje `1`: nie ma jeszcze żadnych plików dziennika na
  dysku, więc nie trzeba zachowywać zgodności ze starym układem.
