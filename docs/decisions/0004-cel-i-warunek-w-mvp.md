# 0004: Cel i warunek w MVP, budżet i podgląd w wersji 2

Data: 2026-12-20 · Status: przyjęta

## Kontekst

Kierunek rozwoju „baza bezpieczna dla agentów AI” (sekcja w `docs/PLAN.md`)
opisuje zapytanie z intencją z czterema elementami: cel, warunek, budżet i
tryb podglądu z odnogami. Trzeba było zdecydować, które z nich wchodzą do
MVP. Część z nich wpływa na format WAL, więc decyzja zapada przed krokiem 3.

Sam mechanizm WAL nie jest nowy: Postgres, SQLite i MySQL stosują go od
dziesięcioleci. Wyróżnikiem projektu są dowody (udawany dysk, decyzja 0002)
i format dla agentów.

## Rozważane

1. **Całość w wersji 2.** Najszybsze MVP, ale wersja 2 może wymagać zmiany
   formatu WAL.
2. **Cel i warunek w MVP, budżet i podgląd w wersji 2.**
3. **Wszystkie cztery w MVP.** Najmocniejsza historia, ale MVP mniej więcej
   się podwaja.

## Decyzja

Opcja 2.

- **Cel**: transakcja może nieść jedno zdanie „po co”, zapisane w WAL.
  Odtwarzacz zdarzeń (decyzja 0003) pokazuje je przy każdej transakcji.
  Miejsce pola: rekord `Begin` (decyzja 0007).
- **Warunek**: zapis wykonuje się tylko, jeśli obecna wartość klucza jest taka,
  jak podał wywołujący (compare-and-set). Gdy się nie zgadza, baza nic nie
  zapisuje i wyjaśnia dlaczego. Warunek nie trafia do WAL: baza sprawdza go,
  zanim dopisze rekord.
- **Budżet odpowiedzi** i **tryb podglądu z odnogami**: wersja 2.

## Dlaczego

- Cel i warunek są tanie (szacunek: kilka godzin), a od pierwszej wersji
  pokazują wyróżnik projektu.
- Format WAL od początku ma miejsce na cel, więc wersja 2 go nie zmienia.
- Warunek rozwiązuje też realny problem: po awarii w trakcie zatwierdzania
  klient nie wie, czy transakcja przeszła. Powtórka z warunkiem nie wykona
  przelewu drugi raz.
- Odnogi są duże (kilka wersji drzewa naraz, scalanie) i zależą od sposobu
  zapisu stron, który wybieramy w kroku 3.

## Koszt i ograniczenia

- MVP rośnie o kilka godzin pracy.
- Budżet i podgląd, czyli połowa formatu dla agentów, zostają poza MVP.
  README musi to jasno mówić.
