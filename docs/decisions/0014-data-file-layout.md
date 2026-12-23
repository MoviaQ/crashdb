# 0014: Data file layout and creating a database

Date: 2026-12-22 · Status: accepted

## Context

`docs/PROJEKT.md` says that `data.db` has two superblocks and pages, but it does
not say where they lie, how to recognise an interrupted database creation or what
to do after an `fsync` error of the superblock. CD-006 must settle this, because
it writes the file for the first time.

## Decision

1. **Positions in the file.** The file is divided into slots of 4 KB. Slots 0 and
   1 are superblocks, and page `N` lies in slot `N` (from 2). "Page count" in the
   superblock is the count of all slots, including superblocks.
2. **Which superblock.** An odd generation lies in slot 0, an even one in slot 1.
   A new one therefore always replaces the older one.
3. **Creating a database.** An empty leaf and generation 1 superblock, `fsync`,
   generation 2 superblock, `fsync`. The database exists only from the second
   superblock.
4. **Interrupted creation.** When the second superblock is empty or only partly
   written, and the file has at most 3 slots and no foreign data, opening refuses
   with the message "creation was interrupted". Only an explicit create database
   may finish it, never a plain open.
5. **Open writes the chosen superblock again** and does `fsync`. After a failed
   `fsync` the system may show a superblock that is not on disk. Without this step
   the next checkpoint would destroy the only durable one.
6. **Checkpoint error.** After an error writing pages it can be retried. After an
   error writing the superblock it is unknown which version lies on disk, so
   further checkpoints are rejected until the database is opened again.

Amendments from decision 0013 lie in one map for the whole tree, not in a separate
one per page. Changes of one page are a range of keys in that map. The result is
the same and the code is simpler.

## Cost and limits

- Opening a database writes to the file, so it does not work on a read-only medium.
- The file does not shrink; free slots are reused.
- A file zeroed completely or truncated to zero looks like interrupted creation.
  Once the journal exists (CD-011), creation must refuse if the journal exists.
- When the newest superblock gets corrupted, the database opens the previous
  version and does not report it itself, because that looks the same as an
  interrupted checkpoint. Data loss will only be detected by the confirmation mark
  (CD-012).
- There is no lock yet against one database being opened by two programs at once;
  CD-029 adds it, before first use of the database from a terminal (CD-014).
