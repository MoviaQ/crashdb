# 0004: Goal and condition in the MVP, budget and preview in version 2

Date: 2026-12-20 · Status: accepted

## Context

The development direction "a database safe for AI agents" (a section in
`docs/PLAN.md`) describes a request with intent with four elements: goal,
condition, budget and preview mode with branches. We had to decide which of them
enter the MVP. Some of them affect the WAL format, so the decision is made before
step 3.

The WAL mechanism itself is not new: PostgreSQL, SQLite and MySQL have used it for
decades. The project's differentiator is evidence (simulated disk, decision 0002)
and the format for agents.

## Considered

1. **Everything in version 2.** The fastest MVP, but version 2 might require
   changing the WAL format.
2. **Goal and condition in the MVP, budget and preview in version 2.**
3. **All four in the MVP.** The strongest story, but the MVP roughly doubles.

## Decision

Option 2.

- **Goal**: a transaction may carry a single sentence "why", stored in the WAL.
  The event player (decision 0003) shows it for every transaction. Field location:
  the `Begin` record (decision 0007).
- **Condition**: a write happens only if the key's current value is as the caller
  gave it (compare-and-set). When it does not match, the database writes nothing
  and explains why. The condition does not go into the WAL: the database checks
  it before appending the record.
- **Response budget** and **preview mode with branches**: version 2.

## Why

- Goal and condition are cheap (estimate: a few hours), and from the first version
  they show the project's differentiator.
- The WAL format has room for the goal from the start, so version 2 does not
  change it.
- A condition also solves a real problem: after a crash during commit the client
  does not know whether the transaction went through. A retry with a condition
  does not perform the transfer twice.
- Branches are big (several tree versions at once, merging) and depend on the page
  write method we choose in step 3.

## Cost and limits

- The MVP grows by a few hours of work.
- Budget and preview, which is half of the agent format, stay outside the MVP. The
  README must say so clearly.
