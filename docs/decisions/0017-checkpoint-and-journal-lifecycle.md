# 0017: When to checkpoint and how the journal file lives

Date: 2026-12-23 · Status: accepted

## Context

[`docs/PROJEKT.md`](../PROJEKT.md), section 10, left the moment of a checkpoint to
be chosen from a measurement. CD-011 also had to say when a checkpoint may fail
and what a missing journal means.

## Measurement

`cargo run --release --example checkpoint`, one run of two shown, macOS
(`F_FULLFSYNC`), 100 changes of 400 B per transaction, 200 000 possible keys.
Linux was not measured.

| Journal | One commit | Checkpoint pause | Opening after a crash |
|---|---|---|---|
| 1 MiB | 5.0 ms | 30 ms | 58 ms |
| 4 MiB | 5.3 ms | 66 ms | 151 ms |
| 16 MiB | 5.1 ms | 131 ms | 423 ms |
| 64 MiB | 4.8 ms | 440 ms | 1200 ms |

## Decision

1. A checkpoint happens when the journal holds **4 MiB** or more. The pause stays
   under 0.1 s, opening after a crash under 0.2 s, and the changes waiting in
   memory stay small.
2. The checkpoint runs at the start of the next commit, not at the end of the one
   that filled the journal. If it fails, the error cannot hide a transaction that
   is already saved.
3. Any failed checkpoint stops writes until the database is opened again.
4. The journal is created after the data file and is never removed. Opening
   creates a missing journal only for a database that never made a checkpoint.
   Otherwise it refuses.

## Cost and limits

- Writing large amounts in big transactions would be faster with a bigger limit.
  CD-018 can change the number; it is not part of the file format.
- Rule 4 does not notice a lost journal of a database that was never
  checkpointed. The confirmation mark (CD-012) does.
