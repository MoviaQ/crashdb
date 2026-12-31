# MVP plan: a database you can kill in the middle of a write

How it works and its guarantees: [project document](PROJEKT.md).

## Vision

Build from scratch a small key–value database engine with a visualizer for its
internals. The demo makes one promise: **committed data survives killing the
process at any moment, and an unfinished transaction disappears without damaging
the database.**

This is not a PostgreSQL or SQLite clone. It is a systems project showing disk
pages, a B+ tree, a WAL journal, transactions, crash recovery and correctness
testing.

## Recommended MVP stack

- **Core: Rust** ([decision 0001](decisions/0001-rust-instead-of-go.md)) — a strict
  compiler works like an extra reviewer of code written by AI.
- **Visualizer: a static player of recorded events** ([decision 0003](decisions/0003-event-player-instead-of-live-visualizer.md)) —
  B+ tree, pages, cache, WAL and a recovery timeline; GitHub Pages. React +
  TypeScript ([decision 0021](decisions/0021-player-in-react.md)).
- **Communication: an event journal file** — the engine writes events, the page
  replays them. No server; a live version is possible later.
- **CI: GitHub Actions** — unit tests, property tests and crash tests.

## MVP scope

### In scope

- Keys and values as byte strings with size limits: key up to 128 B, value up to
  1 KB, transaction up to 1000 changes ([decision 0009](decisions/0009-size-limits.md)).
- Operations: `Put`, `Get`, `Delete`, scanning a key range.
- For agents ([decision 0004](decisions/0004-goal-and-condition-in-mvp.md)):
  **goal** stored in the WAL and a write **condition** (compare-and-set). Goal
  history in the database: the last 100 000 transactions, read-only only
  ([decision 0006](decisions/0006-goal-history-in-the-database.md)). A database
  setting "require goal" ([decision 0007](decisions/0007-goal-at-begin-and-require-goal-setting.md)).
- Fixed-size pages of 4 KB.
- A B+ tree stored on pages.
- A page cache with a fixed number of frames, using an LRU or clock policy.
- Multiple open transactions, committed in order; reads see the last committed state.
- Group commit: one `fsync` for transactions committed at the same time
  ([decision 0011](decisions/0011-performance-goal-and-group-commit.md)).
- A WAL journal with checksums.
- A checkpoint that writes dirty pages and shortens the WAL.
- Recovery after killing the process.
- An engine event journal (a file).
- A player: tree, pages, cache, WAL, transactions and recovery step by step,
  replayed from recorded crash scenarios.
- A terminal recording as an extra.
- A benchmark against SQLite and LMDB. Goal: with many agents at once, faster
  commits of small transactions than SQLite, at the same durability
  ([decision 0011](decisions/0011-performance-goal-and-group-commit.md)).

### Out of MVP scope

- Response budget and preview mode with branches for agents (version 2, decision 0004).
- "Before → after" values in goal history entries (version 2, decision 0006).
- A visualizer connected live to a running database (decision 0003).
- SQL and query planning.
- MVCC and concurrent commits.
- A network server; "many agents" in the MVP means many threads of one program.
- Replication, Raft and distribution.
- Compression, encryption and large values exceeding a page. Exception: the shared
  key prefix stored once per page and shortened keys on internal pages
  ([decision 0013](decisions/0013-frozen-page-and-amendments.md)).
- Merging partially empty B+ tree nodes after deletions. An entry disappears
  immediately, and an empty leaf returns to the free page pool
  ([decision 0010](decisions/0010-findings-from-the-project-document.md)).

## Architecture

```text
Player (static page)
      ▲  reads the event journal file
      │
Rust engine + CLI
      │
      ├── Transaction manager
      ├── B+ tree
      ├── Buffer pool
      ├── WAL
      └── Page file + superblock
            │
            └── Disk gate: a real file or a simulated disk in tests
```

On-disk files, record format, checkpoint and startup after a crash are described
only in the [project document](PROJEKT.md).

## Development direction: a database safe for AI agents

Status: idea accepted on 2026-12-20. Goal and condition enter the MVP; budget and
preview mode enter version 2 ([decision 0004](decisions/0004-goal-and-condition-in-mvp.md)).

**Idea.** An AI agent is a database user with different needs than a human: it
makes mistakes and guesses keys, it has a limited context window, it retries
operations after an interruption and it needs human supervision. Instead of SQL,
the agent sends a **request with intent**: a format designed from the start for
these needs.

Each agent request carries four elements:

1. **Goal**: a single sentence "why" (for example "move order 42 to completed").
   Stored in history together with the change, so later one sees not only what
   changed but also why. History covers the last 100 000 transactions and is
   read-only; the goal is an agent's declaration, not proof
   ([decision 0006](decisions/0006-goal-history-in-the-database.md)).
2. **Condition**: "change only if the current value is X" (compare-and-set). When
   the agent acts on stale knowledge, the database refuses instead of overwriting.
3. **Budget**: a limit on response size matched to the agent's context window.
   Larger results arrive in chunks.
4. **Preview mode**: changes first go to an agent branch (like a git branch). The
   database shows the "before → after" difference, and a human or rule approves
   merging or rejects the whole thing.

Database answers explain errors and offer hints, instead of returning only "not
found" (for example "there is no key `order/042`; similar: `orders/042`").

**Connection to the rest of the plan.** Branches and time travel are cheap with
copy-on-write page writes (old page versions stay on disk), which
[decision 0005](decisions/0005-copy-on-write-page-writes.md) adopted.

**Honest about novelty.** Individual elements exist (database branches: Dolt, Neon;
conditional writes: compare-and-set). What is new is combining them into one
format designed for an agent as a user.

## Milestones

Tasks and their status: [KANBAN.md](../KANBAN.md).

0. **Specification and model tests** (3–5 h) — formats, crash points, a reference
   model on a map. Done when it is known which data survives every crash.
1. **Disk gate, simulated disk, pages and B+ tree** (16–26 h) — a simulated disk
   with crashes ready before the tree; 100 thousand random keys survive closing
   and reopening, range scan is correct; deleting entries and empty leaves works.
2. **Page cache** (8–12 h) — with a small cache, eviction is visible and results
   are correct.
3. **WAL and transactions** (10–16 h) — a committed transaction survives a restart,
   an aborted or unfinished one does not change data.
4. **Killing and recovery** (8–14 h) — at least 1 000 random crash scenarios end
   in a correct state; a deliberately broken engine is detected.
5. **Benchmark and group commit** (6–10 h + grouping) — measurement first, then
   grouping, then measurement again and the same crash tests.
6. **Visualizer and portfolio packaging** (6–10 h + visualizer) — one command, GIF,
   README, green CI.

Order: engine, tests and CLI until the end of stage 4; the visualizer after them.

## Definition of done

1. The demo works with one command.
2. You can write data, kill the database during a transaction, start it again and
   see correct recovery.
3. Property tests and crash tests pass in CI.
4. README explains the architecture, guarantees, limitations and benchmark results.
5. A video or GIF shows the main promise in less than a minute.
