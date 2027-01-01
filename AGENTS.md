# AGENTS.md — working rules in crashdb

The database guarantees and the on-disk data format are described in
[docs/PROJEKT.md](docs/PROJEKT.md). Scope and stage order: [docs/PLAN.md](docs/PLAN.md).
Reasons behind decisions: [docs/decisions/](docs/decisions/). Tasks and their
status: [KANBAN.md](KANBAN.md) (kept in Polish) and cards in [docs/tasks.md](docs/tasks.md).

## Rules

- New code, comments, messages and documentation are written in English
  ([decision 0012](docs/decisions/0012-agent-request-format.md)). Only the working
  board `KANBAN.md` stays in Polish.
- Read `docs/PROJEKT.md` and the task card before you change code.
- One task has one owner and ends with one PR. Take the task in `KANBAN.md`
  (write the owner and move it to "W toku") before you start coding.
- Do not add features from later cards.
- Tests are written together with code and cover error cases too, not only
  successful ones.
- Changing a guarantee or the on-disk format requires a new decision in
  `docs/decisions/` approved by Maciej.
- The engine reaches the disk only through the disk gate (from CD-002). Outside
  the gate do not use `std::fs` or any other file calls. This rule applies to
  the engine source in `crates/crashdb/src`; tests and examples may use
  `std::fs` directly because they set up real-file scenarios.
- When finished, write the evidence into `KANBAN.md`: commands, result and commit.
  Also write what was not checked.
- When code and `docs/PROJEKT.md` disagree, stop and report it.

## Checking

CI calls the same script, and runs the tests on Ubuntu and macOS.
`scripts/check.sh` requires Python 3.11+ (for `tomllib` in `scripts/check_repo.py`):

```sh
scripts/check.sh             # before every commit: code and tests
scripts/check.sh environment # third-party libraries and workflow (cargo-deny, zizmor)
scripts/check.sh coverage    # tests execute at least 90% of lines (cargo-llvm-cov)
scripts/check.sh mutants     # whether tests catch broken code (cargo-mutants)
```

The last three require the tools named in parentheses. Without them, wait for CI.
Work is done when `CI OK` is green.

## When CI is red

- Fix the code or the test. Do not weaken the rule, the threshold or the test, and
  do not use `#[ignore]`.
- An exception to a rule is `#[expect(rule, reason = "...")]` at one place, with a
  real reason. `#[allow]` is blocked.
- If `cargo mutants` reports `MISSED`, a test that checks the result is missing. If
  the broken version behaves the same as the good one, simplify the code. Only when
  that is impossible, propose an exception in `.cargo/mutants.toml`.
