# 0015: Strona wewnętrzna może mieć jednego potomka

Data: 2026-12-22 · Status: przyjęta

## Kontekst

Usuwanie (CD-007) wyrzuca z drzewa puste liście. Stronie wewnętrznej może wtedy
zostać jeden potomek, a dotąd kontrola drzewa uznawała taką stronę za uszkodzoną.
`docs/PROJEKT.md`, sekcja 7, mówi też, że częściowo zapełnionych stron nie
łączymy.

## Rozważane

- **A. Pozwolić na jednego potomka.** Nic się nie łączy, a liście zostają na
  równej głębokości.
- **B. Przenosić jedynego potomka do sąsiedniej strony.** Format bez zmian, ale
  więcej kodu w checkpoincie i łączenie stron.

## Decyzja

Wariant A, wybrany przez Macieja.

- Strona wewnętrzna ma co najmniej jednego potomka.
- Podział nadal daje każdej części co najmniej dwóch (decyzja 0013).
- Strona główna z jednym potomkiem ustępuje mu miejsca w tym samym checkpoincie.
- Gdy znikną wszystkie klucze, stroną główną jest pusty liść.
- Kontrola drzewa odrzuca więcej niż 64 poziomy pod stroną główną. Bez minimum
  dwóch potomków spreparowany plik mógłby mieć łańcuch tysięcy stron i przepełnić
  stos.

## Koszt i ograniczenia

- Program sprzed tej decyzji odrzuci plik z taką stroną jako uszkodzony. Numer
  wersji formatu się nie zmienia, bo baza nie jest jeszcze wydana.
- Po losowym usuwaniu mogą zostać strony z jednym potomkiem, które wydłużają
  drogę do liścia, dopóki ich poddrzewo się nie opróżni.
