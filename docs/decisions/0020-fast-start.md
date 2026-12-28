# 0020: Start without reading the whole database

Date: 2026-12-28 · Status: accepted

## Context

CD-043 asks for a startup no slower than SQLite. Two rules from
[decision 0010](0010-findings-from-the-project-document.md) and
[`docs/PROJEKT.md`](../PROJEKT.md), section 5, make that impossible: every startup
reads the whole tree, and every startup ends with a checkpoint. The checkpoint
costs five `fsync` calls, about 4 ms each on the measured Mac, even when there is
nothing to recover. The tree walk grows with the size of the database.

SQLite and LMDB do neither. LMDB has no page checksums at all, and SQLite does not
check its pages at startup.

## Options

- **A.** Keep both rules. Startup stays at tens of milliseconds and grows with the
  database.
- **B.** Check pages when they are first read, and make a checkpoint at startup
  only when it is needed.
- **C.** As B, but also check the whole tree in the background after startup. This
  needs a second reader of the file and a way to report damage late.

## Decision: B

1. Startup checks the superblocks, the journal and the confirmation mark as today.
   It does not walk the tree.
2. Every page read from disk is checked when it is read: checksum, page number and
   generation. On its first visit it is also checked against the page above it:
   layout, size limits, key range, depth, and that no other path leads to it. A
   page that fails gives an error, never a wrong value.
3. The whole tree is walked before the first checkpoint after startup, because
   only then free pages are needed. A page is never reused before that walk
   succeeds. When it fails, the database stops accepting writes.
4. When the journal is empty and the mark is healthy, startup writes nothing. This
   does not prove that the superblock is on disk: a checkpoint can start with an
   empty journal and fail in its last `fsync`. So the first commit after startup
   writes the current superblock again and calls `fsync` before it adds anything
   to the journal. A journal with valid records therefore proves that its
   superblock is on disk.
5. When the journal is not empty and ends cleanly, startup replays it, writes the
   same bytes again, calls `fsync` once and keeps appending to it. The bytes are
   written again because after a failed `fsync` the system may show data that is
   not on disk, and the next `fsync` does not save it. When the journal ends in
   the middle of a transaction, its end is damaged, or the mark is missing or
   damaged, startup makes a checkpoint as today.
6. A new `close` makes a checkpoint, so the next startup finds an empty journal.
   SQLite does the same when its last connection closes.
7. The `check` command still walks the whole tree on request.

When no commit came first, the first checkpoint after startup writes the current
superblock again before anything else, as every startup did until now.

The on-disk format does not change.

## Cost and limits

- Damage in a page is reported when the page is read or at the first checkpoint,
  not at startup. A database with a damaged page starts, and the healthy keys can
  be read. Promise 3, "damage is not hidden", still holds, but later.
- Tests that expected a refusal to start because of a damaged tree page expect the
  error on the first read, check or checkpoint instead. Maciej approved this
  exception to the CD-043 card on 2026-12-28.
- A program that ends without `close` leaves the journal, so its next startup
  replays it.
- The first commit after startup makes one more `fsync`.
- Until the first checkpoint the engine remembers where it met every page it read.
- The first checkpoint after startup takes longer by the tree walk.
- After a crash startup still replays up to 4 MiB of journal.
