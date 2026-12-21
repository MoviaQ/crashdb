# 0001: Silnik w Ruście zamiast Go

Data: 2026-12-19 · Status: przyjęta

## Kontekst

Plan MVP proponował Go. Kod silnika pisze głównie AI, a ja (Maciej) nadzoruję
architekturę. Projekt ma pokazać, że potrafię dowieźć dobrze zaprojektowany
system za pomocą AI.

## Rozważane

- **Go**: prosty, szybki start, wbudowane testy.
- **Rust**: surowy kompilator odrzuca wiele błędów (np. wyścigi danych) przed
  uruchomieniem programu.
- C/C++, Python: odrzucone (błędy pamięci / słabe do pracy na bajtach).

## Decyzja

Rust dla silnika. Wizualizator: React + TypeScript (do potwierdzenia przy
etapie wizualizatora).

## Dlaczego

Kompilator Rusta działa jak dodatkowy recenzent kodu pisanego przez AI.
Szybkość nie jest powodem: wąskim gardłem jest zapis na dysk (`fsync`),
nie język.

## Koszt

Kod trudniejszy do czytania. Akceptuję, bo nadzoruję założenia i dowody
(testy), nie każdą linijkę.
