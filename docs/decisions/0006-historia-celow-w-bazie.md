# 0006: Historia celów w bazie, ostatnie 100 000 transakcji

Data: 2026-12-20 · Status: przyjęta

## Kontekst

Decyzja 0004 wprowadziła **cel**: jedno zdanie „po co”, które agent dołącza
do transakcji. Cel trafia do WAL, ale checkpoint skraca WAL, więc bez osobnego
miejsca cel znika po pierwszym checkpoincie. Plan obiecuje, że później widać,
dlaczego coś się zmieniło. Trzeba ustalić, gdzie ta historia żyje i jak długo.

## Rozważane

1. **Tylko w WAL i w dzienniku zdarzeń odtwarzacza.** Najprościej, ale baza
   po checkpoincie nie odpowie, dlaczego wartość jest taka.
2. **Cała historia jako wpisy w bazie.** Odpowiada zawsze, ale rośnie bez
   końca.
3. **Wpisy w bazie, tylko ostatnie N transakcji.** Stałe miejsce, ale klucz
   zmieniany rzadko traci swoje „dlaczego”.

## Decyzja

Opcja 3, z limitem ustawianym przez użytkownika.

- Każda zatwierdzona transakcja z celem dostaje pod kluczem
  `_historia/<numer transakcji>` wpis z czasem i celem oraz osobny mały wpis
  na każdy zmieniony klucz. Bez starych wartości. (Poprawka 2026-12-21: lista
  kluczy w jednym wpisie nie zmieściłaby się w limicie z decyzji 0009.)
- Przechowywane są ostatnie **100 000** transakcji. Limit jest ustawieniem,
  w tym „bez limitu”. Przy każdym zatwierdzeniu ponad limit silnik usuwa
  najstarszą transakcję z historii.
- Cel ma do **500 znaków** (i do 1000 bajtów, decyzja 0009). Dłuższy cel baza odrzuca z wyjaśnieniem.
- Gdy zmiana klucza jest starsza niż przechowywana historia, baza odpowiada
  wprost: „zmiana starsza niż ostatnie N transakcji, historia nie jest
  przechowywana”. Brak wpisu nie może wyglądać jak brak zmian.

Zasady przeciw usprawiedliwianiu błędów celem:

1. **Fakty zapisuje silnik, nie agent.** Numer transakcji, czas i listę
   zmienionych kluczy wypełnia baza. Agent podaje tylko zdanie celu.
2. **Historia tylko do odczytu.** Klucze `_historia/…` zapisuje wyłącznie
   silnik. Zwykły zapis lub usunięcie takiego klucza baza odrzuca z
   wyjaśnieniem.
3. **Cel jest oznaczony jako deklaracja.** W odpowiedziach bazy i w
   odtwarzaczu pole nazywa się „cel podany przez agenta”, nie „powód”.

## Wersja 2: wartości „przed → po”

Historia będzie mogła przechowywać starą i nową wartość każdego zmienionego
klucza (ustawienie, domyślnie wyłączone). Każda wartość dostanie osobny wpis,
bo razem nie zmieściłyby się w limicie 1 KB. Pozwala to porównać
deklarację ze skutkiem, np. cel „obniżka”, a cena wzrosła. Razem z trybem
podglądu (decyzja 0004) człowiek widzi tę różnicę przed zatwierdzeniem.

Żeby wersja 2 nie wymagała przebudowy, wpis z celem od MVP ma numer wersji
formatu, a wartości dochodzą jako nowe wpisy obok istniejących.

Koszt: przy wartości do 1 KB historia rośnie o maksymalnie ok. 2 KB na każdy
zmieniony klucz (stara i nowa wartość).

## Dlaczego

- Odpowiedź „dlaczego ta wartość jest taka” chroni przed tym, że drugi agent
  „naprawi” celową zmianę.
- 100 000 wpisów to ok. 20 MB (szacunek: ok. 200 bajtów na wpis przy krótkim
  celu i kilku kluczach; duże transakcje zajmą więcej). Miejsce jest tanie, utrata „dlaczego” boli.
- Wpisy w drzewie przeżywają checkpoint i odzyskiwanie tak samo jak dane, bez
  osobnego mechanizmu.

## Koszt i ograniczenia

- Każde zatwierdzenie z celem dopisuje wpisy i, ponad limitem, usuwa wszystkie
  wpisy najstarszej transakcji.
- Szukanie ostatniej zmiany danego klucza przegląda historię od końca.
- Cel to deklaracja: baza nie sprawdza, czy jest prawdziwy. Porównanie ze
  skutkiem przychodzi w wersji 2.
- W MVP nie ma pola „kto”: bez logowania byłaby to tylko nazwa podana przez
  klienta.
- Rozmiar wpisu to szacunek. Zmierzymy go w demo.
