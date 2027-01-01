# crashdb

A small key–value database engine with a visualizer for its internals.

Promise: **committed data survives killing the process at any moment, and an unfinished transaction disappears without damaging the database.**

MVP plan: [docs/PLAN.md](docs/PLAN.md).
How it works, what it promises and known gaps: [docs/PROJEKT.md](docs/PROJEKT.md).
Format, request and exit-code decisions: [docs/decisions/](docs/decisions/)
(request and response format: [decision 0012](docs/decisions/0012-agent-request-format.md)).

## Status

Stages 0–5 are done: decisions and model, disk gate and simulated disk, pages and
B+ tree, page cache, WAL and transactions, crash recovery, crash scenarios, tests
of tests, benchmark against SQLite and LMDB, and group commit. Stage 6
(visualizer and portfolio) remains.

Threads of one program can commit through `SharedDatabase`; transactions waiting
at the same time share one `fsync`. On an Apple M2 Pro this gave 5.4x (8 threads)
and 35.9x (50 threads) more commits per second than SQLite with one writer at the
same durability. With one thread the two are level, and LMDB reads and scans
about 2–3x faster than crashdb
([report](docs/benchmarks/2026-12-31-cd-019.md)).

Tasks and their status live in [KANBAN.md](KANBAN.md) (the working board stays in
Polish). Next work: the event journal, player and demo (CD-020–CD-023).

## CLI quickstart

Build the CLI with `cargo build -p crashdb-cli` or run it through `cargo run`
(the examples use `cargo run -q -p crashdb-cli -- ...`).

Create a database, then inspect or change its settings while it is closed:

```sh
mkdir -p ./db
cargo run -q -p crashdb-cli -- create ./db
cargo run -q -p crashdb-cli -- ./db settings --require-goal false --history-len 1000
cargo run -q -p crashdb-cli -- ./db settings
cargo run -q -p crashdb-cli -- ./db check
```

One JSON object is one request; a write request is one whole transaction. Keys and
values are UTF-8 strings in JSON, and a goal is required unless the database
allows an empty one:

```sh
# Add a key only if it does not exist yet, then update it only if it holds 69.
cargo run -q -p crashdb-cli -- ./db '{"goal":"add price","changes":[{"put":"price/42","value":"69","if_absent":true}]}'
cargo run -q -p crashdb-cli -- ./db '{"goal":"holiday discount","changes":[{"put":"price/42","value":"59","if_value":"69"}]}'

# Read a key, scan a half-open range [from, to), read its goal history, delete it.
cargo run -q -p crashdb-cli -- ./db '{"get":"price/42"}'
cargo run -q -p crashdb-cli -- ./db '{"scan":{"from":"price/","to":"price0"}}'
cargo run -q -p crashdb-cli -- ./db '{"history":"price/42"}'
cargo run -q -p crashdb-cli -- ./db '{"goal":"cleanup","changes":[{"delete":"price/42"}]}'
```

Responses are JSON, for example `{"ok":true,"tx":1}`, `{"ok":true,"value":"59"}`,
`{"ok":true,"items":[{"key":"price/42","value":"59"}],"skipped":0}` and
`{"ok":true,"found":true,"tx":2,"time":"2026-12-23T10:00:00Z","goal_declared_by_agent":"holiday discount"}`.
A refusal has `"ok":false`, a stable `error` code and a human `message`, for
example `condition_failed`, `goal_required`, `limit_exceeded`, `reserved_key`,
`not_text`, `invalid_request`, `read_only`, `commit_unknown` or `storage_error`.

## Exit status and limits

`crashdb-cli` exits `0` only when the response has `"ok": true` or a text command
succeeds; every `"ok": false` refusal, usage error or failed text command exits
`1`. A closed stdout pipe exits `0` without a message. See
[decision 0012](docs/decisions/0012-agent-request-format.md) for the full format
and all refusal codes.

Limits: key up to 128 bytes, value up to 1 KB, up to 1000 changes per transaction,
goal up to 500 characters and 1000 bytes ([decision 0009](docs/decisions/0009-size-limits.md)).
JSON carries text only; binary values in JSON are planned for version 2. One
program holds the database lock at a time ([card CD-029](docs/tasks.md#cd-029));
a second open fails with "the database is already open" and writes nothing. The crash tests prove
the promises on the simulated disk and on `kill -9`; they do not check real power
loss, and the known gaps are listed in
[section 5 of the project document](docs/PROJEKT.md#5-startup-after-a-crash).
