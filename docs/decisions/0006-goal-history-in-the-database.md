# 0006: Goal history in the database, the last 100 000 transactions

Date: 2026-12-20 · Status: accepted

## Context

Decision 0004 introduced the **goal**: a single sentence "why" that an agent
attaches to a transaction. The goal goes into the WAL, but a checkpoint shortens
the WAL, so without a separate place the goal disappears after the first
checkpoint. The plan promises that later one sees why something changed. We must
decide where this history lives and for how long.

## Considered

1. **Only in the WAL and in the player's event journal.** Simplest, but after a
   checkpoint the database will not answer why a value is what it is.
2. **The whole history as database entries.** Always answers, but grows without
   end.
3. **Entries in the database, only the last N transactions.** Fixed space, but a
   key changed rarely loses its "why".

## Decision

Option 3, with a user-set limit.

- Every committed transaction with a goal gets, under the key
  `_history/<transaction number>`, an entry with the time and goal, plus a separate
  small entry for every changed key. No old values. (Amendment 2026-12-21: the
  list of keys in one entry would not fit within the limit from decision 0009.)
- The last **100 000** transactions are kept. The limit is a setting, including
  "no limit". On every commit beyond the limit the engine deletes the oldest
  transaction from history.
- The goal has up to **500 characters** (and up to 1000 bytes, decision 0009). A
  longer goal the database rejects with an explanation.
- When a key's change is older than the stored history, the database says so
  directly: "change older than the last N transactions, history is not stored".
  A missing entry must not look like no change.

Rules against justifying mistakes with a goal:

1. **The engine records facts, not the agent.** The transaction number, time and
   list of changed keys are filled in by the database. The agent supplies only the
   goal sentence.
2. **History is read-only.** Keys `_history/…` are written only by the engine. An
   ordinary write or delete of such a key the database rejects with an explanation.
3. **The goal is marked as a declaration.** In database answers and in the player
   the field is called "goal declared by agent", not "reason".

## Version 2: "before → after" values

History will be able to store the old and new value of every changed key (a
setting, off by default). Each value will get a separate entry, because together
they would not fit within the 1 KB limit. This makes it possible to compare a
declaration with the result, for example a goal "discount" while the price went
up. Together with preview mode (decision 0004) a human sees this difference
before approving.

So that version 2 does not require a rebuild, the entry with the goal from the MVP
has a format version number, and values arrive as new entries next to existing
ones.

Cost: with values up to 1 KB, history grows by at most about 2 KB per changed key
(old and new value).

## Why

- The answer "why is this value what it is" protects against another agent
  "fixing" an intentional change.
- 100 000 entries is about 20 MB (estimate: about 200 bytes per entry with a short
  goal and a few keys; large transactions will take more). Space is cheap, losing
  the "why" hurts.
- Entries in the tree survive checkpoints and recovery just like data, with no
  separate mechanism.

## Cost and limits

- Every commit with a goal appends entries and, beyond the limit, deletes all
  entries of the oldest transaction.
- Finding a key's last change scans history from the end.
- The goal is a declaration: the database does not check whether it is true.
  Comparison with the result comes in version 2.
- The MVP has no "who" field: without login it would only be a name given by the
  client.
- The entry size is an estimate. We will measure it in the demo.
