# crashdb

A small key–value database engine with a visualizer for its internals.

Promise: **committed data survives killing the process at any moment, and an unfinished transaction disappears without damaging the database.**

MVP plan: [docs/PLAN.md](docs/PLAN.md).

## Status

Stages 1–2 are done: simulated disk, B+ tree and page cache; stage 3 is in progress (journal and transactions).
The [project document](docs/PROJEKT.md) is approved.
Tasks: [KANBAN.md](KANBAN.md) (the working board stays in Polish). Merged into `main`: disk gate (CD-002),
simulated disk (CD-003), page format (CD-004), B+ tree (CD-005), copy-on-write and checkpoint (CD-006),
deleting from the tree (CD-007), page cache (CD-008), journal format (CD-010) and strict CI
(CD-024–CD-028). Next: database file lock (CD-029) and transactions (CD-011).
