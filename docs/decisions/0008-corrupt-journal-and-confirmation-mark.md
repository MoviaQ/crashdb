# 0008: Corrupt journal and confirmation mark

Date: 2026-12-21 · Status: accepted

## Context

At startup the database may find a corrupt record in the WAL. There are two
causes:

- **An ordinary crash** while writing the last transaction. Nobody received a
  "committed" answer, so it may be skipped.
- **A broken disk.** An already confirmed transaction got corrupted. Silently
  skipping it would break the project's promise.

## Considered

Behaviour at startup:

- **A.** Always skip the rest of the journal and start. May silently lose
  confirmed data.
- **B.** Distinguish the two cases.
- **C.** Always refuse. The database would not start on its own after an ordinary
  power loss.

The journal alone is not enough when the **last** transaction is corrupt: both
cases look the same. Hence the "confirmed through N" mark, saved:

1. before the "committed" answer: a second `fsync` per transaction, committing
   about twice as slow (estimate),
2. after the answer, in the background.

## Decision

Behaviour B with the mark written in the background.

- The next transaction goes into the WAL only after the previous `fsync`
  succeeded. (Decision 0011: the same applies to whole groups of transactions.)
- After a successful `fsync` of transaction N, the engine writes "confirmed
  through N" in a separate file `data.mark`. The file has two copies with CRC,
  written in alternation. Its `fsync` goes in the background, at the latest after
  about a second, and when the database is closed.
- Reading the WAL ends at the first corrupt record. The database **refuses to
  start** and says what is corrupt when:
  - a valid record of a later transaction lies beyond the damage (decision 0011:
    whose "confirmed through N" field covers the missing transaction), or
  - the mark points to a transaction newer than the last one recovered from the
    WAL or covered by a checkpoint.
- In the remaining cases the database skips the unfinished tail, removes it from
  the WAL (`fsync`) and starts.
- A missing or corrupt mark does not block startup, but the database reports it.
- After a journal `fsync` error the engine stops accepting writes.

## Why

- The mark is created only after the transaction's `fsync`, so an ordinary crash
  never causes a false refusal to start.
- It also detects a journal whose end simply disappeared.
- A separate file reduces the risk that one damaged place destroys the record and
  the mark at once.
- Background writing does not lengthen committing.

## Cost and limits

- Gap: within about a second after a commit, power disappears and the disk
  corrupts exactly the last record. The database treats it as an ordinary crash.
- The mark detects data loss but does not recover it. That requires a second copy,
  preferably on another disk (outside the MVP).
- Simultaneous corruption of the record and the mark remains undetected.
- The simulated disk (decision 0002) must also be able to corrupt already written
  data, not only lose unsynchronised writes.
