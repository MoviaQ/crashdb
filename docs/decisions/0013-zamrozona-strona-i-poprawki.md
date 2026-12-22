# 0013: Zamrożona strona i poprawki

Data: 2026-12-22 · Status: proponowana (wariant B i wyjątek od zakazu kompresji
wybrał Maciej 2026-12-22; ten opis czeka na zatwierdzenie)

Numer 0012 jest zajęty przez decyzję z karty CD-009.

## Kontekst

`docs/PROJEKT.md` nie mówi, jak wpisy leżą wewnątrz strony. Pierwsza wersja
CD-005 ma prosty układ, który marnuje miejsce:

- każdy wpis powtarza cały klucz, choć sąsiednie klucze zwykle zaczynają się tak
  samo (np. `_historia/00000…`),
- na każdy wpis idzie 6 bajtów narzutu, a część z nich da się wyliczyć,
- przy kluczach dopisywanych po kolei, jak w historii celów, strony zostają w
  połowie puste.

Każda dodatkowa strona to więcej zapisu w checkpoincie i dłuższy start, bo start
sprawdza całe drzewo (decyzja 0010).

## Rozważane

- **A. Obecny układ, pełne strony przy dopisywaniu.** Najmniej pracy, ale klucze
  nadal się powtarzają.
- **B. Zamrożona strona i poprawki.** Ciasny układ, składany raz przy
  checkpoincie.
- **C. Drzewo z buforami (Bε-drzewo).** Zmiany czekają też na wyższych stronach.
  Na stronie 4 KB bufor mieści tylko 3 największe wpisy, a poprawność po awarii
  trudniej udowodnić.

Liczba liści w symulacji (model na wymyślonych danych, nie pomiar silnika; dla B
partie po 1000 zmian):

| Dane | Dziś | A | B |
|---|---|---|---|
| Historia, 100 tys. wpisów | 3125 | 1640 | 1136 |
| Małe wartości, losowa kolejność, 100 tys. | 1609 | 1616 | 1051 |
| Wartości 400 B, losowa kolejność, 30 tys. | 4647 | 4972 | 4788 |

## Decyzja

Wariant B. Składa się z dwóch części, które powstają osobno.

### 1. Układ treści strony (CD-005)

Pozycje są liczone od początku treści strony, liczby są little-endian, `n` to
liczba wpisów z nagłówka. Nagłówek strony z CD-004 się nie zmienia.

| Kolejność | Liść | Strona wewnętrzna |
|---|---|---|
| 1 | długość wspólnego początku (`u8`) | tak samo |
| 2 | wspólny początek kluczy | tak samo |
| 3 | `n` razy: koniec wpisu (`u16`) i długość reszty klucza (`u8`) | `n` razy: koniec wpisu (`u16`) |
| 4 | wpisy: reszta klucza, wartość | wpisy: reszta klucza, numer potomka (`u64`) |
| 5 | zera do końca strony | tak samo |

- Wpis zaczyna się tam, gdzie kończy się poprzedni, a pierwszy zaraz za częścią 3.
  Długość wartości wynika więc z obliczenia i nie trzeba jej zapisywać.
- Wspólny początek jest zawsze najdłuższy możliwy. Te same wpisy dają więc zawsze
  te same bajty, a kontrola drzewa może złożyć stronę drugi raz i porównać.
- Na stronie wewnętrznej pierwszy klucz jest pusty i nie liczy się do wspólnego
  początku.
- **Krótkie drogowskazy.** Przy podziale liścia strona wyżej dostaje tylko tyle
  początkowych bajtów klucza, ile trzeba, by odróżnić lewą stronę od prawej.

Przykład: `klient/1` = `69` i `klient/2` = `120` zajmują 21 bajtów zamiast 33 (`17,1` to koniec wpisu i długość reszty klucza).

```text
7 │ klient/ │ 17,1 │ 21,1 │ 1 69 │ 2 120 │ zera…
```

**Podział na dwie strony zawsze się udaje:**

- Nowy klucz ze środka strony ma ten sam wspólny początek co sąsiedzi. Strona
  rośnie tylko o ten wpis, więc wystarczy podział na pół według bajtów.
- Wspólny początek może się skrócić tylko wtedy, gdy nowy klucz trafia na sam
  początek albo koniec. Jeśli połowy się wtedy nie mieszczą, nowy wpis dostaje
  własny liść, a stare wpisy mieszczą się tak jak wcześniej.
- Strona wewnętrzna musi mieć co najmniej 2 potomków, więc tam nowy wpis odchodzi
  razem z sąsiednim.

### 2. Poprawki obok strony (CD-006)

- Strona liścia w pamięci się nie zmienia. Zmiany czekają obok niej, ułożone
  według kluczy. Odczyt patrzy najpierw w poprawki, potem na stronę, a skan łączy
  oba źródła.
- Checkpoint składa każdą zmienioną stronę raz, od liści w górę. Strony wewnętrzne
  nie mają poprawek, bo zmieniają się tylko przy tym składaniu.
- Gdy wpisy nie mieszczą się na jednej stronie, są dzielone na pół, aż każda część
  się zmieści. Wyjątek: jeśli wszystkie zmiany leżą za ostatnim starym kluczem i
  zajmują co najmniej pół strony, strony są zapełniane po kolei do końca.
- Nowe strony powstają osobno i wchodzą do drzewa na końcu, więc błąd niczego nie
  zmienia.
- Poprawki giną przy awarii, ale odtwarza je dziennik (od CD-011). Gwarancje z
  `docs/PROJEKT.md` się nie zmieniają.
- Usunięcie (CD-007) to poprawka „nie ma tego klucza”. Znika przy najbliższym
  składaniu i nigdy nie trafia do pliku danych. To nie są znaczniki „usunięte”,
  które odrzuciła decyzja 0010, bo tamte zostawałyby na dysku do przebudowy.
- Gdy cache (CD-008) wyrzuca stronę z poprawkami, najpierw ją składa.

## Dlaczego

- Mniej stron to mniej zapisu, odczytu i krótszy start.
- Copy-on-write (decyzja 0005) i tak zapisuje zmienioną stronę w nowym miejscu,
  więc składanie jej od zera nic nie psuje, a pozwala pakować wpisy ciasno.

## Koszt i ograniczenia

- **Wyjątek od planu.** `docs/PLAN.md` wyklucza z MVP kompresję. Wyjątek dotyczy
  tylko wspólnego początku i krótkich drogowskazów. Wartości nie są kompresowane.
- Przy długich wartościach zysku prawie nie ma.
- Klucz nie leży już na stronie w jednym kawałku, więc skan musi go skleić i
  zwraca jego kopię. Szybkości odczytu nie zmierzono; pokaże ją CD-018.
- Do CD-006 każde wstawienie nadal składa stronę od nowa, a historia zapełnia
  strony w połowie. Do tego czasu drzewo jest tylko w pamięci.
- Wersja formatu zostaje `1`, bo nie ma jeszcze żadnych plików z danymi.

## Po zatwierdzeniu

- Razem z kodem CD-005: dopisać układ do `docs/PROJEKT.md` (sekcja 3) i wyjątek do
  `docs/PLAN.md`.
- Dopisać część 2 do wymagań CD-006 w `docs/tasks.md` oraz do sekcji 2 (krok 6),
  4 i 7 w `docs/PROJEKT.md`.
