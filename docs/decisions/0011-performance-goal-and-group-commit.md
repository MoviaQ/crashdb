# 0011: Performance goal and group commit

Date: 2026-12-21 · Status: accepted

## Context

The database is meant to be very fast. Most commit time is usually spent in
`fsync`, that is waiting until the disk confirms a write. We cannot omit it without
breaking the project's promise.

## Considered

1. **"One of the fastest databases on the market".** LMDB and RocksDB have been
   refined for years, and goal history and tree checking at startup cost us time.
   A promise we cannot defend.
2. **Speed without `fsync`.** Good numbers, broken promise. Rejected.
3. **A measurable goal and group commit.** One `fsync` for many transactions
   committed at the same time.

## Decision

Option 3. Group commit enters the MVP.

**Goal:** with many agents at once, crashdb commits small transactions faster than
SQLite, at the same write durability. For one agent and for reads we show a
comparison with SQLite and LMDB, also where we lose.

**Order:** correctness → measurement → optimising. Grouping is built after the
crash tests (stage 4), and the same tests must pass after it is added.

**Grouping rules:**

- Many transactions may be open at once. Each collects changes in memory.
- They are committed in order. A condition is checked at commit, against the state
  after all earlier transactions, including those in the same group.
- A group goes to the WAL together and gets one `fsync`. Only then do its
  transactions get a "committed" answer, and changes become visible to reads.
- The next group goes to the WAL only after the previous `fsync` succeeded.
- After a crash, the beginning of the last group may remain, always in order and
  without gaps.

**Format change:** `Begin` carries the "confirmed through N" field: the number of
the last transaction with a completed `fsync` at the moment of writing. The field
is in the format from the start. It replaces the rule from decision 0008 that the
mere presence of a later transaction proves the previous one was confirmed: within
a group that is no longer true.

## Why

- Many agents writing at once is our main use case.
- Having the field from the start means grouping does not change the file on disk.

## Cost and limits

- With one agent, grouping gives nothing.
- An agent that read a value and writes it **without a condition** may overwrite
  another agent's change. A condition protects against this, which is why the
  documentation and demo always use it.
- In the MVP "many agents" means many threads of one program. There is no network
  server in scope.
- Whether the goal is achievable will only show in measurement. A negative result
  goes into the README too.
