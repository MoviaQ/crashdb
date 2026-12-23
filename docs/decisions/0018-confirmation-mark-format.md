# 0018: Format of the confirmation mark and its background sync

Date: 2026-12-23 · Status: accepted

## Context

[Decision 0008](0008-uszkodzony-dziennik-i-znacznik-potwierdzenia.md) says that
`data.mark` holds "confirmed through N" in two copies with a CRC, written in
turns, and that its `fsync` runs in the background, at most about a second later,
and on close. It does not give the byte layout or say who runs that `fsync`.

## Decision

### Layout

Two slots, at offset 0 and offset 4096, so that one damaged sector cannot take
both. All numbers are little-endian.

| Bytes | Field |
|---|---|
| `0..4` | magic `CRMK` |
| `4..8` | version, `1` |
| `8..16` | `confirmed_through` (`u64`) |
| `16..20` | CRC32C of bytes `0..16` |

The mark is the highest `confirmed_through` of the valid slots. A new value goes
to the other slot. Transaction numbers only grow, so no sequence number is needed.

### Background sync

The disk gate gets one operation: "make this file durable within one second".
The real file does it on a helper thread. The simulated disk does it at a moment
chosen by the seed, or not at all before a crash, so every scenario still repeats
from one number. The engine itself has no threads and no clock.

The mark is also synced before the journal is cut and when the database closes.
A failed sync of the mark stops writes, like a failed journal sync.

### Missing or damaged mark

Opening does not fail. The database reports it to the caller and writes a new
mark, also for databases created before this decision. The same holds for one
slot that cannot be read; when no slot is readable, opening fails with the disk
error.

## Rejected

- Syncing only at the next commit and on close: an idle database would keep the
  mark unsynced for any length of time, which widens the gap accepted in 0008.
- Syncing before every answer: rejected in 0008.

## Cost and limits

- One helper thread per open database with a real file.
- The extra `fsync` may slow commits that run at the same moment. Not measured;
  CD-018 measures it.
