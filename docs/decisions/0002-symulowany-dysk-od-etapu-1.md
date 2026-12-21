# 0002: Udawany dysk do testów awarii od etapu 1

Data: 2026-12-20 · Status: przyjęta

## Kontekst

Główna obietnica crashdb: zatwierdzone dane przetrwają awarię. Test przez
ubicie procesu (`kill -9`) tego nie dowodzi: system operacyjny dalej działa
i zapisuje na dysk wszystko, co program zostawił w jego buforze. Taki test
przechodzi nawet wtedy, gdy w kodzie brakuje `fsync` przed potwierdzeniem
transakcji. Prawdziwego odcięcia prądu nie da się powtarzać w CI.

## Rozważane

- **A: tylko `kill -9`.** Tanie, ale nie wykrywa brakującego `fsync`,
  uciętych stron ani zapisów w innej kolejności.
- **B: udawany dysk od etapu 1.** Wykrywa wszystkie trzy rodzaje błędów od
  początku projektu.
- **C: udawany dysk od etapu 4.** Ta sama siła dowodu, ale wymaga przeróbki
  kodu z etapów 1–3, a błędy zapisu wychodzą późno.
- **D: gotowe narzędzie (LazyFS).** Bez własnego kodu symulacji, ale działa
  tylko na Linuksie i trudniej odtworzyć dany scenariusz.

Szczegółowe objaśnienie z interaktywnym modelem: `reports/symulowany-dysk.html`.

## Decyzja

Opcja B. Silnik sięga po dysk wyłącznie przez jedną bramkę (zapis, odczyt,
`fsync`). W demo za bramką jest prawdziwy plik, w testach udawany dysk w
pamięci. Na komendę „awaria” udawany dysk wyrzuca niezsynchronizowane zapisy,
może uciąć stronę w połowie i zmienić kolejność zapisów. Każdy scenariusz
wynika z jednego ziarna losowania, więc da się go odtworzyć jedną komendą. Na
końcu dochodzi mały test `kill -9` na prawdziwym pliku.

## Dlaczego

Bez udawanego dysku wynik „1000 scenariuszy awarii, 0 błędów” w README
mógłby być zielony mimo złamanej obietnicy. To przeczy zasadzie „dowody
zamiast zapewnień”.

## Koszt i ograniczenia

- Około 6–10 h dodatkowej pracy (szacunek). Akceptuję, bo kod pisze AI.
- Symulacja jest tak dobra jak nasz opis zachowania dysku. Dysk, który kłamie
  o wykonaniu `fsync`, i różnica `fsync` / `F_FULLFSYNC` na macOS są poza jej
  zasięgiem; obsługuje je osobny kod i test na prawdziwym pliku.
- Udawany dysk tylko sprawdza ochronę danych. Samą ochronę dają WAL, `fsync`
  przed potwierdzeniem i odzyskiwanie po restarcie.
