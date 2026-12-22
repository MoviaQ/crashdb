# crashdb

Mały silnik bazy klucz–wartość z wizualizatorem wnętrza.

Obietnica: **zatwierdzone dane przetrwają ubicie procesu w dowolnym momencie, a niedokończona transakcja zniknie bez uszkodzenia bazy.**

Plan MVP: [docs/PLAN.md](docs/PLAN.md).

## Status

Etap 1 — szkielet silnika w Ruście i CI. [Dokument projektu](docs/PROJEKT.md) zatwierdzony.
Zadania: [KANBAN.md](KANBAN.md). Połączone z `main`: bramka dyskowa (CD-002), udawany dysk
(CD-003), format strony (CD-004), drzewo B+ (CD-005), copy-on-write i checkpoint (CD-006) oraz
ścisłe CI (CD-024). Następne: usuwanie z drzewa (CD-007), cache stron (CD-008) i format dziennika
(CD-010).
