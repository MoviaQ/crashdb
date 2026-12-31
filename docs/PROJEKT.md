# crashdb project document

Date: 2026-12-21 · Status: approved by Maciej

This document says what the database promises, how it keeps that promise and how
we will prove it. Reasons behind choices are in `docs/decisions/`, and stages are
in `docs/PLAN.md`.

## 1. What we promise

1. **Committed stays.** Once the database answers "committed", the change
   survives killing the program and a power loss.
2. **All or nothing.** After a crash, a transaction is visible either in full or
   not at all.
3. **Damage is not hidden.** When the database detects that the disk corrupted
   committed data, it says so instead of silently returning wrong data.

**What we do not promise:**

- Recovering data after disk corruption. We detect it, but we have no second copy.
- Protection against a disk that claims it wrote when it did not.
- Detecting every kind of damage. Known gaps are described in section 5.
- That an answer always arrives. If a crash happens right before the answer, the
  transaction may have been saved even though the client does not know. It should
  then check the state or retry the write with a condition.

## 2. How a write flows

1. An agent opens a transaction and gives a **goal**, for example "holiday
   discount". The goal cannot be changed later. The engine reports it to the event
   journal straight away, which the player uses.
2. The agent submits changes. They may have a **condition**: "only if the price
   is 69". Changes wait in memory.
3. At commit, the database checks conditions. One failed condition rejects the
   whole transaction. Then it appends to the journal `Begin` with the goal, all
   changes and `Commit` with the time.
4. `fsync`, that is the command "really write to disk". Transactions committed at
   the same time form a group and share one `fsync`.
5. The database answers "committed" to all transactions in the group.
6. Changes and history entries go into the in-memory tree as amendments waiting
   next to the pages ([decision 0013](decisions/0013-frozen-page-and-amendments.md)),
   and in the background a "confirmed through N" mark is saved.
7. From time to time a **checkpoint** moves changes from memory into the data file.

Reads see only the last committed state.

Many transactions may be open at once, but they are committed in order. A
condition sees all earlier transactions, including those in the same group. A
write without a condition may overwrite another agent's change. The next group
goes to the journal only after the previous `fsync` succeeded. When the journal
`fsync` returns an error, the database stops accepting writes.

Shape of requests, answers and refusals, and English as the project language:
[decision 0012](decisions/0012-agent-request-format.md).

## 3. What lies on disk

| File | Contents |
|---|---|
| `data.db` | Two superblocks (tabs) and tree pages of 4 KB each |
| `data.wal` | Journal of changes since the last checkpoint |
| `data.mark` | Mark "confirmed through transaction N", two copies ([decision 0018](decisions/0018-confirmation-mark-format.md)) |

A **page** has a type, its own number, an entry count, a generation and a
checksum. The number lets us detect a page written in the wrong place. The shared
key prefix is stored once on the page, followed tightly by entries in key order.
Exact layout: [decision 0013](decisions/0013-frozen-page-and-amendments.md).
Positions of pages and superblocks in the file:
[decision 0014](decisions/0014-data-file-layout.md).

A **superblock** has the format version, generation, root page number, page count,
number of the last transaction covered by a checkpoint, its position in the
journal (LSN), database settings, a random identifier of the current journal and
a checksum.

A **journal record** has a length, the next number (LSN), transaction number, type,
body and checksum. The journal identifier from the superblock is included in the
checksum. Thanks to this, the database does not confuse a record with an old
journal or with a value someone crafted to look like a record. Exact layout:
[decision 0016](decisions/0016-journal-format.md).

| Record type | Body |
|---|---|
| `Begin` | goal (may be empty if settings allow it) and the "confirmed through N" field |
| `Put` | key and value |
| `Delete` | key |
| `Commit` | commit time and number of changes in the transaction |

**Limits:** key 128 bytes, value 1 KB, transaction 1000 changes, goal 500
characters and 1000 bytes. Exceeding a limit is a refusal with an explanation.

**Settings:** "require goal" and history length (100 000 transactions by default).
A human changes them with a separate command while the database is closed, not
an agent with a request.

## 4. Checkpoint

A checkpoint happens only between groups of transactions.

1. Rebuild every page with amendments from scratch and write changed pages in new
   places. Do not touch the old ones.
2. `fsync` the data file.
3. Write the superblock in the place of the older of the two, with a new journal
   identifier.
4. `fsync`.
5. Make sure the confirmation mark is on disk, then shorten the journal and
   `fsync` it.
6. Return old pages for reuse.

The first checkpoint after startup begins with a walk of the whole tree, which
checks every page and finds the free ones, and then writes the current superblock
again. When a page is corrupt or has a generation newer than the superblock,
nothing is written and the database stops accepting writes
([decision 0020](decisions/0020-fast-start.md)). Closing the database makes a
checkpoint when the journal is not empty.

Until the end of step 4 the old tree version and the full journal are valid. From
that moment the new version is valid. There is no moment when both are missing.

## 5. Startup after a crash

1. Pick the valid superblock with the higher generation. When both are corrupt,
   refuse to start.
2. Do not walk the tree. Every page is checked when it is read from disk: its
   checksum, number and generation, and on the first visit also its key range and
   place in the tree. A corrupt page gives an error, never a wrong value
   ([decision 0020](decisions/0020-fast-start.md)).
3. Replay transactions from the journal in order, up to the first corrupt record.
   Do not execute anything after it, but **scan the rest byte by byte** for
   valid records. The length stored in a corrupt record may also be wrong, so it
   must not be trusted.
4. Determine **R**, the last transaction we have (from a checkpoint or from the
   journal), and **P**, the last one we know was confirmed. P is the larger of two
   numbers: the confirmation mark or the highest "confirmed through N" field
   found in the journal.
5. **If P is greater than R, confirmed data was lost: refuse to start** and say
   which transactions are missing.
6. Otherwise start working. With an empty journal and a healthy mark, nothing is
   written. A journal that ends cleanly is written again in place, synchronised
   with `fsync` and continued. The first commit after startup writes the current
   superblock again with `fsync` before it touches the journal. In the remaining cases make a checkpoint and clear
   the journal.

Example: the database recovered transactions up to 56, record 57 is corrupt.

| What is visible | P | Result |
|---|---|---|
| Mark 56, nothing after 57 | 56 | Ordinary crash, start without 57 |
| Mark 57 | 57 | Confirmed 57 was lost, refusal |
| Mark 56, then 58 with "confirmed through 57" | 57 | Confirmed 57 was lost, refusal |
| Mark 56, then 58 with "confirmed through 56" | 56 | Interrupted group, start without 57 and 58 |

**Known gaps:**

- Power disappears up to about a second after commit, before the mark is saved,
  and the disk corrupts exactly the last transaction.
- The mark gets corrupted, along with the last transaction or the newer
  superblock.
- The mark did not manage to save, and at once both the confirmed transaction and
  the `Begin` records pointing to it get corrupted.
- With group commit, all transactions of the last group name the same earlier
  transaction in "confirmed through N". When the disk corrupts one of them before
  the mark is saved, the database starts without a warning and drops that
  confirmed transaction and every later one of the group, not only one
  ([decision 0011](decisions/0011-performance-goal-and-group-commit.md)).

A corrupt mark does not block startup, but the database reports it.

## 6. Goal history

- `_history/<number>/0000` contains the time and goal, and `_history/<number>/0001`
  and following contain one entry per changed key. Entry `0000` also has the format
  version number, so "before → after" values can arrive in version 2 as separate
  entries. The number has a fixed length so entries lie in order.
- The database builds history itself from `Begin`, changes and `Commit` records.
  After a crash it therefore recreates exactly the same entries.
- An agent may read history but may not change it.
- The goal is shown as "goal declared by agent", because it is a declaration.
- A transaction without a goal has no `0000` entry, but leaves `_history/<number>/0001`
  and following markers of changed keys, so a question about them does not
  attribute them to an older goal. When asked about a key with no entry (including
  one changed without a goal), the database says the change is older than history
  or was made without a goal.

## 7. Deletion

A deletion waits in memory as an amendment, and building a page during a
checkpoint removes it from the page. A "deleted" marker never reaches the data
file. When a leaf page becomes empty, it disappears from the tree and returns to
the free pool. We do not merge partially filled pages, so an internal page may
have one child. A root page with one child gives way to it
([decision 0015](decisions/0015-internal-page-with-one-child.md)).

## 8. How we will prove it

**Simulated disk.** The engine reaches the disk only through one gate. In tests,
a simulated disk stands behind it, and on a crash it loses writes without `fsync`,
cuts them in half and reorders them. It can also return an error and corrupt data
already written. Every scenario can be repeated from one number (seed).

**Model.** Next to the database, a test keeps a plain list "what should be
inside". After every crash, the database state, together with history, must equal
the state after all confirmed transactions. It may additionally contain only the
beginning of a group that was being committed: in order and without gaps.

| Crash moment | What must be there after startup |
|---|---|
| Creating a new database | Empty database or no database, never half |
| Changes still in memory | The transaction is absent |
| During journal write or before the end of `fsync` | The transaction is all there or absent |
| After `fsync`, before the answer | The transaction is all there |
| After the answer, before the mark | The transaction is all there |
| Halfway through writing the mark | Nothing is lost, the database starts |
| Checkpoint: writing pages | Old tree and journal give the full state |
| Checkpoint: halfway through the superblock | The second superblock and journal give the full state |
| Checkpoint: before shortening the journal or during it | Full state, nothing is executed twice |
| During recovery | The next startup gives the same result |

Separate tests corrupt confirmed data, including the newer superblock after the
journal was shortened, and check that the database refuses to start. For a
corrupt tree page they check that the database reports it when the page is needed
and never returns a wrong value.

**Tests of the tests themselves.** We deliberately break the engine, for example
remove `fsync` before the answer or swap checkpoint steps 2 and 3. The tests must
detect this. Without that, "0 errors" could mean the tests check nothing.

**Real disk.** At the end there is a small test of killing the process on a real
file. On macOS we use `F_FULLFSYNC`, because ordinary `fsync` does not guarantee
writing to the medium there.

Results (number of scenarios, seeds, errors) are produced in CI and go into the
README.

**Speed.** Goal: with many agents at once, commit small transactions faster than
SQLite, at the same durability. We show results for one agent and for reads next
to SQLite and LMDB, including where we lose. We optimise only after the crash
tests, which must pass again.

## 9. Changes compared to the first plan

They came out when assembling the decisions into one document. Approved on
2026-12-21 as decision 0010:

1. **Immediate deletion.** The plan assumed "deleted" markers and periodic tree
   rebuilding. History, however, removes old entries on almost every transaction,
   so garbage would grow without end. Deletion must also be built earlier: before
   goal history, not in stage 5.
2. **Only committed transactions go into the journal.** An abandoned one leaves no
   trace in it, so `Abort` and `Checkpoint` records are unnecessary. The player
   knows an abandoned transaction's goal from the event journal.
3. **The first checkpoint after startup checks the whole tree.** There is no need
   to keep a list of free pages. Until 2026-12-28 every startup did this and ended
   with a checkpoint; [decision 0020](decisions/0020-fast-start.md) moved it,
   because startup took longer, the larger the database.
4. A **journal identifier** protects against confusing records, and a **mark
   saved before shortening the journal** lets us detect a corrupt superblock.
5. **Settings live in the superblock** and are changed while the database is
   closed.
6. **Tests of the tests themselves** from section 8. This is a new part of the
   scope.

## 10. What can wait

- When to make a checkpoint: after 4 MiB of journal
  ([decision 0017](decisions/0017-checkpoint-and-journal-lifecycle.md)).

None of these blocks the simulated disk, which is where we start.
