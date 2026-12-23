# 0019: History entry format and the history length setting

Date: 2026-12-23 · Status: accepted

## Context

[`docs/PROJEKT.md`](../PROJEKT.md), section 6, and decisions
[0006](0006-goal-history-in-the-database.md) and
[0012](0012-agent-request-format.md) say that history lives in the tree under
`_history/<transaction>/0000`, `0001` and following, each `0000` carries the
format version, time and the agent's goal, and each following entry names one
changed key. They do not fix the bytes of those values, nor how "no limit" is
written in the `history_len` setting.

## Decision

### Keys

The transaction number is 20 decimal digits and the entry number is 4 decimal
digits, so entries sort in numeric order:

- `_history/<tx_id:020>/0000` — header, one per transaction with a non-empty
  goal.
- `_history/<tx_id:020>/<index:04>` — index `1..=1000`, one per changed key in
  transaction order, for every transaction that changed keys.

The underscore prefix `_history/` is reserved. A put or delete under it is
refused with `ReservedKey` and writes nothing. Reads and scans see these entries
like any other tree entry.

### Values

The header value is little-endian:

| Offset | Size | Field |
|---|---|---|
| `0..4` | 4 B | format version (`u32`), `1` |
| `4..12` | 8 B | commit time in Unix seconds (`u64`) |
| `12..14` | 2 B | goal length in bytes (`u16`) |
| `14..` | goal length | goal in UTF-8 |

The largest header is 1014 B, inside the 1 KB value limit. Decoding checks the
length, version, UTF-8 and the goal limits from decision 0009, and returns a
`HistoryError` instead of panicking.

Each per-key entry's value is the raw changed key bytes (at most 128 B). A
delete is a changed key like a put. A transaction with an empty goal writes no
header, only its per-key entries; they mark the newest change so a query cannot
report an older goal. A query that finds the key among those entries returns
"not found", matching the "no goal" part of the answer.

### Length setting

`Settings.history_len` is the number of most recent transactions kept, counted
by transaction number:

- `0` disables history,
- `u64::MAX` means no limit,
- any `N` keeps transactions with `tx_id > last_tx - N`.

After a commit at `tx_id`, entries of transaction `tx_id - N` are removed. The
removal also runs while replaying the journal, so the stored history is the
same after a crash. Default stays 100 000.

### Query

`Database::history(key)` searches stored transactions from newest to oldest.
It returns `HistoryAnswer::Found` with the transaction id, commit time and goal
of the latest transaction that changed the key, or `HistoryAnswer::NotFound`.
The not-found message is the one from decision 0012:

> No entry: the key was never changed, the change is older than the stored
> history, or it had no goal.

## Why

- Fixed-width numbers make the per-transaction entries a contiguous range,
  which is needed to remove the oldest transaction.
- Raw key bytes make a per-key entry small and need no escaping; the key limit
  already bounds it.
- The version in the header leaves room for adding "before → after" entries in
  version 2 of the project.
- A missing entry cannot be told apart from the three cases above without
  looking outside history, so the answer names all three, as decision 0012
  already promised.

## Cost and limits

- Every change adds one entry, and every history query walks transactions
  backwards until it finds the key.
- History entries live in the same tree and are checkpointed with it; a
  100 000-transaction window can hold hundreds of thousands of entries.
- Setting `history_len` while the database is closed is exposed by CD-014; the
  engine already stores the value in the superblock.
