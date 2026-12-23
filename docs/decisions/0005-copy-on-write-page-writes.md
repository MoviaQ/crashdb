# 0005: Writing pages with copy-on-write

Date: 2026-12-20 · Status: accepted

## Context

A crash can interrupt writing a page halfway: the page is then partly old, partly
new. Replaying operations from the WAL will not fix such a page, because it
assumes a consistent tree from the last checkpoint. We must choose how pages reach
the disk so that the project's promise ("committed data survives killing the
process at any moment") is true.

The variants were checked with a simulation: inserting a key into a full leaf
(page split) and a crash at every checkpoint step, including halfway through
writing a page.

## Considered

1. **Copy-on-write** (LMDB, bbolt). Changed pages go to new places, old ones stay
   untouched. At the end of a checkpoint the superblock switches the root.
2. **In-place write without protection.** In the simulation a crash during a page
   write corrupts the tree. Rejected.
3. **In-place write with a scratch copy** (double-write, MySQL/InnoDB). Each page
   first goes to the scratch area, then to the original place. After a crash a
   corrupt page is rebuilt from the scratch copy.
4. **Full page images in the WAL** (PostgreSQL). Before a page's first change
   after a checkpoint, its copy goes into the WAL.

Variants 1, 3 and 4 passed the crash simulation at every step. They differ in
cost and simplicity, not safety.

## Decision

Variant 1, copy-on-write.

Rules:

- A page used by a saved superblock is never overwritten. Changing a leaf
  rewrites the path from the leaf to the root onto new pages.
- Two superblocks used in alternation, each with a generation number, the LSN of
  the last checkpoint and a CRC. After a crash the valid one with the higher
  generation is chosen. An interrupted superblock write corrupts only that one;
  the other points to the previous, full tree version.
- Checkpoint order: new pages → `fsync` → superblock → `fsync` → shorten WAL →
  release old pages. Old pages return to the pool only once the new superblock is
  durable.
- A page evicted from the cache before a checkpoint also goes to a new place,
  never onto a page from a saved version.
- The WAL stays: a commit is one appended record and `fsync`, and rewriting pages
  happens in bulk at a checkpoint.

## Why

- The easiest correctness to prove: the old version is always whole on disk, so
  there is no separate procedure for repairing corrupt pages. Fewer places for a
  bug and less to test.
- Write cost is comparable to double-write. An estimate (not a measurement), for a
  tree of about 3 levels: 1 change is about 3 pages with copy-on-write and 2 with
  double-write; 100 changes in different leaves is about 100–130 pages with
  copy-on-write and 200 with double-write, because higher pages in the tree are
  shared. Committing a transaction costs the same in both.
- Old tree versions stay on disk, which is the basis of preview mode with
  branches in version 2 (decision 0004).

## Cost and limits

- We need to track free pages; without that the data file only grows.
- The file may fragment (tree pages scattered across the file).
- The costs in the table are estimates from building the tree. We will measure
  them on the simulated disk (decision 0002) once the engine exists.
- The simulation assumes a completed write is durable. An `fsync` ordering error
  will only be checked by tests on the simulated disk.
