# crashdb

Mały silnik bazy klucz–wartość z wizualizatorem wnętrza.

Obietnica: **zatwierdzone dane przetrwają ubicie procesu w dowolnym momencie, a niedokończona transakcja zniknie bez uszkodzenia bazy.**

Plan MVP: [docs/PLAN.md](docs/PLAN.md).

## Status

Etapy 1–2 gotowe: udawany dysk, drzewo B+ i cache stron; trwa etap 3 (dziennik i transakcje).
[Dokument projektu](docs/PROJEKT.md) zatwierdzony.
Zadania: [KANBAN.md](KANBAN.md). Połączone z `main`: bramka dyskowa (CD-002), udawany dysk
(CD-003), format strony (CD-004), drzewo B+ (CD-005), copy-on-write i checkpoint (CD-006),
usuwanie z drzewa (CD-007), cache stron (CD-008), format dziennika (CD-010) oraz ścisłe CI
(CD-024–CD-028). Następne: blokada pliku bazy (CD-029) i transakcje (CD-011, po decyzji CD-009).
