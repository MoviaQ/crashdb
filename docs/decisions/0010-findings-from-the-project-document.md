# 0010: Findings from the project document

Date: 2026-12-21 · Status: accepted

## Context

Assembling decisions 0001–0009 into one document (`docs/PROJEKT.md`) showed places
where the plan was inconsistent or incomplete.

## Decision

1. **Immediate deletion**, without "deleted" markers and periodic tree rebuilding.
   An empty leaf disappears from the tree; we do not merge partially filled pages.
   Deletion is built in stage 1, before goal history.
2. **Only committed transactions go into the WAL.** There are no `Abort` and
   `Checkpoint` records. The event journal knows an abandoned transaction's goal.
3. **Every startup checks the whole tree and ends with a checkpoint.** (Changed by
   [decision 0020](0020-fast-start.md): the first checkpoint after startup checks
   the tree, and startup makes a checkpoint only when it is needed.) Pages the
   tree does not lead to are free, so there is no separate list of free pages on
   disk.
4. A **random journal identifier** lies in the superblock and is included in the
   WAL records' checksum. The confirmation mark is durably saved before shortening
   the WAL.
5. **Database settings lie in the superblock** and are changed while the database
   is closed.
6. **Tests of the tests themselves**: we deliberately break the engine and check
   that the crash tests detect it.

## Why

- History removes old entries on almost every transaction. "Deleted" markers would
  grow without end.
- Fewer record types and no free page list means fewer cases to prove.
- The identifier protects against confusing a record with an old journal or with a
  value crafted to look like a record.
- The mark before shortening the WAL lets us detect a corrupt newer superblock.
- The result "0 errors" is proof only when the tests can find an error.

## Cost and limits

- Startup takes longer, the larger the database.
- Partially empty pages take space until they empty completely.
- Changing settings requires closing the database.
