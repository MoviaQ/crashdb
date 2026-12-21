# 0009: Limity rozmiaru

Data: 2026-12-21 · Status: przyjęta

## Kontekst

Wpis musi zmieścić się na stronie 4 KB, a transakcja czeka w pamięci do
zatwierdzenia. Bez limitu długości nie da się też od razu rozpoznać
uszkodzonego rekordu WAL, który podaje absurdalny rozmiar.

## Decyzja

| Co | Limit |
|---|---|
| Klucz | 128 bajtów |
| Wartość | 1 KB (1024 bajty) |
| Transakcja | 1000 zmian |
| Cel | 500 znaków i nie więcej niż 1000 bajtów |

Po przekroczeniu baza odrzuca zapis i podaje, który limit i o ile
przekroczono. Niczego nie ucina. Rekord WAL dłuższy, niż pozwalają limity, jest
traktowany jako uszkodzony.

## Dlaczego

- Na stronie 4 KB mieszczą się co najmniej trzy największe wpisy, więc strony
  drzewa da się zawsze podzielić.
- Mniejsze transakcje łatwiej sprawdzić człowiekowi.
- Cel mieści się w jednej wartości. Limit bajtów jest potrzebny, bo polska
  litera zajmuje 2 bajty, a emoji 4 lub więcej.

## Koszt i ograniczenia

- Większą pracę trzeba podzielić na kilka transakcji. Awaria między nimi
  zostawi wykonaną tylko część.
- Lista kluczy dużej transakcji nie mieści się w jednym wpisie historii, stąd
  poprawka w decyzji 0006.
