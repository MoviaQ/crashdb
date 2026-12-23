# 0016: Journal format and reading it

Date: 2026-12-22 · Status: accepted

## Context

[`docs/PROJEKT.md`](../PROJEKT.md) says what fields a journal record has and how
the database should read the journal after damage, but it does not give the byte
layout. CD-010 writes the `data.wal` format for the first time, and CD-011 will
append to it and execute transactions from it. Without an established layout,
every format change would break previously written files.

The project document already settles: record types `Begin`, `Put`, `Delete` and
`Commit`, limits from decision 0009, the "confirmed through N" field in `Begin`
(decision 0011), a checksum covering the journal identifier from the superblock,
and the rule "stop at the first damage and scan the rest byte by byte".

## Considered

1. **Records without a magic marker and without position in the checksum.** The
   simplest, but a record copied into a key's value looks the same as a real one,
   and after damage the scan has no way to tell garbage from the start of a record.
2. **Records with a magic marker, length and checksum covering the journal
   identifier and the record's position in the file.** The byte-by-byte scan looks
   for the marker and checks the checksum. Position binds a record to its place, so
   copied bytes in a key's value do not pass verification.
3. **An index of record offsets in a separate file.** Faster lookup after damage,
   but a third file to maintain and extra risk of drifting from the journal.

Variant 2 was chosen.

## Decision

### File and record header

`data.wal` is a sequence of records lying one after another from position 0, with
no file header. All numbers are little-endian. The record header is 32 bytes:

| Position | Size | Field |
|---|---|---|
| `0..4` | 4 B | magic `CRWL` |
| `4..8` | 4 B | total record length (`u32`), including header and checksum |
| `8..16` | 8 B | next number in order (LSN, `u64`) |
| `16..24` | 8 B | transaction number (`u64`) |
| `24` | 1 B | type: `1` = `Begin`, `2` = `Put`, `3` = `Delete`, `4` = `Commit` |
| `25..32` | 7 B | reserved, must be zeros |

The record length must lie within `36..=1192` B. A record longer than the limits
allow (decision 0009) is treated as corrupt.

### Record body

- `Begin`: `confirmed_through` (`u64`), goal length (`u16`), goal in UTF-8. The
  goal may be empty; its mandatoriness is decided by a database setting, not by
  the record format.
- `Put`: key length (`u16`), value length (`u16`), key, value.
- `Delete`: key length (`u16`), key.
- `Commit`: commit time (`u64`, Unix seconds), number of changes (`u32`).

Limits checked on write and read: key 128 B, value 1 KB, goal 500 characters and
1000 B of UTF-8, number of changes in a transaction 1000.

### Checksum

At the end of a record lie 4 bytes of CRC32C computed from:

1. `wal_id` from the superblock (16 B),
2. the record's position in the file (`u64`, little-endian),
3. all bytes of the record before the checksum (header and body).

The journal identifier rejects records from an old journal after a checkpoint and
a crafted value without knowledge of the current identifier. The position rejects
a record copied to another place in the file, for example into a key's value.
`wal_id` sits explicitly in the superblock, so it protects against accidental or
copied bytes, not against someone who can freely change files on disk.

### Reading

1. Records are read from position 0 in order, skipping by their length. The LSN
   number must grow by 1; the first record may have any LSN (after shortening the
   journal it starts at `checkpoint_lsn + 1`, not at 1). After `u64::MAX` there is
   no next number, so the next record is damage.
2. Reading ends without damage when the file is empty or ends exactly on a record
   boundary.
3. The first record that is corrupt, cut short, has a mismatching checksum or an
   unexpected LSN stops reading. The reader records its position and cause.
4. The rest of the file after that place is scanned byte by byte. A record is
   accepted as valid only when it has the current `wal_id`, a checksum matching
   its position and an LSN greater than the last valid one. After finding one, the
   reader skips its whole length, so it does not scan the body or value of the
   found record.
5. Records found after damage are not executed (that is CD-011's role), but they
   are returned together with the highest "confirmed through N" field from all
   valid records. On that basis CD-012 computes P and refuses to start when P > R.

### Why

- The layout is tight: key and value lie without unnecessary fields, and length
  follows from the header and body.
- The magic marker and checksum alone are enough for a reliable byte-by-byte scan
  after damage, even when a corrupt length tells it to jump too far.
- Position in the checksum is not costly, and it closes the simplest way of hiding
  a fake record in a key's value.

## Cost and limits

- The first read loads the whole journal file into memory. With a very large
  journal, CD-011 can read it in chunks without changing the format.
- A record cut short in the middle of the file (not at the end) stops transaction
  execution; further valid records are reported but not executed.
- Position in the checksum assumes the journal always starts at position 0 and is
  not shifted in the file. Shortening the journal means truncating to zero with a
  new `wal_id`.
- The database format version stays `1`: there are no journal files on disk yet,
  so there is no need to preserve compatibility with the old layout.
