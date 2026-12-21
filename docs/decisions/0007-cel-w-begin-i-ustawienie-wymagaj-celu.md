# 0007: Cel w rekordzie Begin, ustawienie „wymagaj celu”

Data: 2026-12-21 · Status: przyjęta

## Kontekst

Decyzja 0004 wprowadziła cel transakcji, a decyzja 0006 jego historię.
Zostały dwa pytania: w którym rekordzie WAL zapisać cel i czy jest
obowiązkowy.

## Rozważane

Miejsce celu:

1. **`Begin`**, czyli przed zmianami.
2. **`Commit`**, czyli po zmianach. Agent mógłby opisać wynik, ale też
   dobrać opis do tego, co już zrobił.

Obowiązkowość:

1. **Zawsze obowiązkowy.** Testy i benchmark wpisywałyby puste cele.
2. **Zawsze opcjonalny.** Agent może celu nie podać i historia ma dziury.
3. **Ustawienie bazy.**

Rozważany był też specjalny cel „test”, który nie trafia do historii.
Odrzucony: agent mógłby tak ukryć prawdziwą zmianę.

## Decyzja

- Agent podaje cel przy otwarciu transakcji i nie może go potem zmienić.
  W WAL cel jest polem rekordu `Begin`.
- Baza ma ustawienie **„wymagaj celu”**. Włączone: zapis bez celu jest
  odrzucany z wyjaśnieniem. Wyłączone: cel można pominąć.
- Odczyt nigdy nie wymaga celu.
- Transakcja bez celu nie dostaje wpisu w historii (decyzja 0006). Testy
  i benchmark działają z wyłączonym wymaganiem.
- Ustawienie wybiera człowiek przy konfiguracji bazy. Nie da się go zmienić
  zapytaniem.

## Dlaczego

- Cel przed zmianami to deklaracja zamiaru, a nie usprawiedliwienie po fakcie.
  W wersji 2 można go porównać ze skutkiem („przed → po”).
- Odtwarzacz może pokazać cel transakcji urwanej lub porzuconej, bo silnik
  zgłasza go do dziennika zdarzeń już przy otwarciu. (Poprawka 2026-12-21:
  w WAL takiej transakcji może nie być, bo trafia tam dopiero przy
  zatwierdzaniu.)
- Za długi cel baza odrzuca, zanim cokolwiek się zmieni.
- O pominięciu historii decyduje człowiek dla całej bazy, nie agent przy
  pojedynczej zmianie.

## Koszt i ograniczenia

- Silnik trzyma cel w pamięci do zatwierdzenia, bo dopiero wtedy powstaje
  wpis historii.
- Baza sprawdza, że cel jest, ale nie sprawdza, czy ma sens.
