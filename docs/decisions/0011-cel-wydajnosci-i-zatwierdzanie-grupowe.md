# 0011: Cel wydajności i zatwierdzanie grupowe

Data: 2026-12-21 · Status: przyjęta

## Kontekst

Baza ma być bardzo szybka. Najwięcej czasu przy zatwierdzaniu zajmuje zwykle
`fsync`, czyli czekanie, aż dysk potwierdzi zapis. Nie można go pominąć bez
złamania obietnicy projektu.

## Rozważane

1. **„Jedna z najszybszych baz na rynku”.** LMDB i RocksDB są dopracowywane od
   lat, a historia celów i sprawdzanie drzewa przy starcie kosztują nas czas.
   Obietnica nie do obrony.
2. **Szybkość bez `fsync`.** Dobre liczby, złamana obietnica. Odpada.
3. **Mierzalny cel i zatwierdzanie grupowe.** Jeden `fsync` dla wielu
   transakcji zatwierdzanych w tym samym czasie.

## Decyzja

Opcja 3. Zatwierdzanie grupowe wchodzi do MVP.

**Cel:** przy wielu agentach naraz crashdb zatwierdza małe transakcje szybciej
niż SQLite, przy tej samej trwałości zapisu. Dla jednego agenta i dla odczytów
pokazujemy porównanie z SQLite i LMDB, także tam, gdzie przegrywamy.

**Kolejność:** poprawność → pomiar → przyspieszanie. Grupowanie powstaje po
testach awarii (etap 4), a te same testy muszą przejść po jego dodaniu.

**Zasady grupowania:**

- Wiele transakcji może być otwartych naraz. Każda zbiera zmiany w pamięci.
- Zatwierdzane są po kolei. Warunek sprawdzany jest przy zatwierdzaniu, względem
  stanu po wszystkich wcześniejszych transakcjach, także z tej samej grupy.
- Grupa trafia do WAL razem i dostaje jeden `fsync`. Dopiero potem jej
  transakcje dostają odpowiedź „zatwierdzone”, a zmiany są widoczne w odczytach.
- Kolejna grupa trafia do WAL dopiero po udanym `fsync` poprzedniej.
- Po awarii z ostatniej grupy może zostać jej początek, zawsze w kolejności
  i bez dziur.

**Zmiana formatu:** `Begin` niesie pole „potwierdzone do N”: numer ostatniej
transakcji z zakończonym `fsync` w chwili zapisu. Pole jest w formacie od
początku. Zastępuje zasadę z decyzji 0008, że sama obecność późniejszej
transakcji dowodzi potwierdzenia poprzedniej: w grupie to już nieprawda.

## Dlaczego

- Wielu agentów piszących naraz to nasz główny przypadek użycia.
- Pole od początku w formacie oznacza, że grupowanie nie zmieni pliku na dysku.

## Koszt i ograniczenia

- Przy jednym agencie grupowanie nic nie daje.
- Agent, który przeczytał wartość i zapisuje ją **bez warunku**, może nadpisać
  zmianę innego agenta. Chroni przed tym warunek, dlatego dokumentacja i demo
  zawsze go używają.
- W MVP „wielu agentów” to wiele wątków jednego programu. Serwera sieciowego nie
  ma w zakresie.
- Czy cel jest osiągalny, pokaże dopiero pomiar. Wynik negatywny też trafia do
  README.
