# AGENTS.md — zasady pracy w crashdb

Gwarancje bazy i format danych na dysku opisuje [docs/PROJEKT.md](docs/PROJEKT.md).
Zakres prac i kolejność etapów: [docs/PLAN.md](docs/PLAN.md). Powody decyzji:
[docs/decisions/](docs/decisions/). Zadania i ich status: [KANBAN.md](KANBAN.md)
oraz karty w [docs/tasks.md](docs/tasks.md).

## Zasady

- Przeczytaj `docs/PROJEKT.md` i kartę zadania, zanim zmienisz kod.
- Jedno zadanie ma jednego właściciela i kończy się jednym PR. Przejmij zadanie
  w `KANBAN.md` (wpisz właściciela i przenieś do „W toku”), zanim zaczniesz kod.
- Nie dodawaj funkcji z późniejszych kart.
- Testy powstają razem z kodem i obejmują też przypadki błędów, nie tylko
  udane.
- Zmiana gwarancji albo formatu na dysku wymaga nowej decyzji w
  `docs/decisions/` zatwierdzonej przez Macieja.
- Silnik sięga po dysk wyłącznie przez bramkę dyskową (od CD-002). Poza bramką
  nie używaj `std::fs` ani innych wywołań plikowych.
- Po zakończeniu wpisz do `KANBAN.md` dowód: komendy, wynik i commit. Wpisz też,
  czego nie sprawdzono.
- Gdy kod i `docs/PROJEKT.md` się nie zgadzają, zatrzymaj się i zgłoś to.

## Sprawdzanie

Uruchamiaj z katalogu głównego repozytorium. CI wykonuje te same polecenia na
Ubuntu i macOS:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
```

Przed commitem możesz poprawić formatowanie przez `cargo fmt --all`.
