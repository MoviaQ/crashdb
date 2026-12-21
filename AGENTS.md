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

Uruchamiaj z katalogu głównego. CI wykonuje te same polecenia, a testy na Ubuntu
i macOS:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --document-private-items --locked
cargo test --workspace --all-features --locked
cargo test --workspace --all-features --locked --release
python3 scripts/check-repo.py
```

CI sprawdza też cudze biblioteki (`cargo deny check`), pokrycie kodu testami
(co najmniej 90% linii) i to, czy testy łapią zepsuty kod (`cargo mutants`).
Praca jest skończona, gdy zielone są `CI OK` i `Strażnik`.

## Gdy CI jest czerwone

- Napraw kod albo test. Nie osłabiaj reguły, progu ani testu i nie używaj
  `#[ignore]`.
- Wyjątek od reguły to `#[expect(regula, reason = "...")]` przy jednym miejscu,
  z prawdziwym powodem. `#[allow]` jest zablokowane.
- `cargo mutants` zgłosił `MISSED`: brakuje testu, który sprawdza wynik. Jeśli
  zepsuta wersja działa tak samo jak dobra, uprość kod. Dopiero gdy się nie da,
  zaproponuj wyjątek w `.cargo/mutants.toml`.
- PR zmieniający zasady (CI, reguły, `AGENTS.md`, decyzje, dokument projektu)
  czeka na etykietę `zgoda-macieja`. Dodaje ją tylko Maciej. Agent nigdy jej nie
  dodaje, nawet gdy ma do tego uprawnienia.
