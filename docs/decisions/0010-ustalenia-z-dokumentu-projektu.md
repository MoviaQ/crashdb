# 0010: Ustalenia z dokumentu projektu

Data: 2026-12-21 · Status: przyjęta

## Kontekst

Składanie decyzji 0001–0009 w jeden dokument (`docs/PROJEKT.md`) pokazało
miejsca, w których plan był niespójny lub niepełny.

## Decyzja

1. **Usuwanie od razu**, bez znaczników „usunięte” i okresowej przebudowy
   drzewa. Pusty liść znika z drzewa, stron zapełnionych częściowo nie łączymy.
   Usuwanie powstaje w etapie 1, przed historią celów.
2. **Do WAL trafiają tylko transakcje zatwierdzane.** Nie ma rekordów `Abort`
   i `Checkpoint`. Cel porzuconej transakcji zna dziennik zdarzeń.
3. **Każdy start sprawdza całe drzewo i kończy się checkpointem.** Strony, do
   których drzewo nie prowadzi, są wolne, więc nie ma osobnej listy wolnych
   stron na dysku.
4. **Losowy identyfikator dziennika** leży w superblocku i wchodzi do sumy
   kontrolnej rekordów WAL. Znacznik potwierdzenia jest trwale zapisany przed
   skróceniem WAL.
5. **Ustawienia bazy leżą w superblocku** i zmienia się je przy zamkniętej
   bazie.
6. **Test samych testów**: celowo psujemy silnik i sprawdzamy, że testy awarii
   to wykrywają.

## Dlaczego

- Historia usuwa stare wpisy przy niemal każdej transakcji. Znaczniki
  „usunięte” rosłyby bez przerwy.
- Mniej typów rekordów i brak listy wolnych stron to mniej przypadków do
  udowodnienia.
- Identyfikator chroni przed pomyleniem rekordu ze starym dziennikiem albo
  z wartością spreparowaną tak, by wyglądała jak rekord.
- Znacznik przed skróceniem WAL pozwala wykryć zepsuty nowszy superblock.
- Wynik „0 błędów” jest dowodem tylko wtedy, gdy testy potrafią znaleźć błąd.

## Koszt i ograniczenia

- Start trwa tym dłużej, im większa baza.
- Częściowo puste strony zajmują miejsce, dopóki nie opróżnią się całkiem.
- Zmiana ustawień wymaga zamknięcia bazy.
