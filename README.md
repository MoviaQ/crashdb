# crashdb

Mały silnik bazy klucz–wartość z wizualizatorem wnętrza.

Obietnica: **zatwierdzone dane przetrwają ubicie procesu w dowolnym momencie, a niedokończona transakcja zniknie bez uszkodzenia bazy.**

Plan MVP: [docs/PLAN.md](docs/PLAN.md).

## Status

Etap 0 — specyfikacja. Otwarta decyzja: sposób zapisu stron (copy-on-write / brak zapisu przed checkpointem / pełne obrazy stron w WAL).
