# 0007: Goal in the Begin record, the "require goal" setting

Date: 2026-12-21 · Status: accepted

## Context

Decision 0004 introduced the transaction goal, and decision 0006 its history. Two
questions remained: in which WAL record to store the goal, and whether it is
mandatory.

## Considered

Place of the goal:

1. **`Begin`**, that is before changes.
2. **`Commit`**, that is after changes. The agent could describe the result, but
   it could also choose a description to match what it already did.

Mandatoriness:

1. **Always mandatory.** Tests and benchmarks would write empty goals.
2. **Always optional.** An agent can omit the goal and history has holes.
3. **A database setting.**

A special goal "test" that does not go into history was also considered. Rejected:
an agent could hide a real change that way.

## Decision

- The agent gives the goal when opening a transaction and cannot change it later.
  In the WAL the goal is a field of the `Begin` record.
- The database has a **"require goal"** setting. On: a write without a goal is
  rejected with an explanation. Off: the goal may be omitted.
- A read never requires a goal.
- A transaction without a goal writes no `0000` history header, but still writes
  per-key `0001+` markers for every changed key so an older goal is not
  misattributed to the new change ([decision 0019](0019-history-entry-format.md)).
  Tests and benchmarks work with the requirement off.
- A human chooses the setting when configuring the database. It cannot be changed
  with a request.

## Why

- A goal before changes is a declaration of intent, not a justification after the
  fact. In version 2 it can be compared with the result ("before → after").
- The player can show the goal of an interrupted or abandoned transaction, because
  the engine reports it to the event journal already at open. (Amendment
  2026-12-21: such a transaction may not be in the WAL, because it only gets there
  at commit.)
- A too-long goal the database rejects before anything changes.
- A human decides about omitting history for the whole database, not an agent per
  single change.

## Cost and limits

- The engine keeps the goal in memory until commit, because only then does the
  history entry come into being.
- The database checks that a goal is present, but not whether it makes sense.
