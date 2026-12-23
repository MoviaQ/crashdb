# 0009: Size limits

Date: 2026-12-21 · Status: accepted

## Context

An entry must fit on a 4 KB page, and a transaction waits in memory until commit.
Without length limits we also cannot recognise a corrupt WAL record right away
when it gives an absurd size.

## Decision

| What | Limit |
|---|---|
| Key | 128 bytes |
| Value | 1 KB (1024 bytes) |
| Transaction | 1000 changes |
| Goal | 500 characters and no more than 1000 bytes |

On exceeding a limit the database rejects the write and says which limit and by
how much it was exceeded. It does not truncate anything. A WAL record longer than
the limits allow is treated as corrupt.

## Why

- A 4 KB page fits at least three largest entries, so tree pages can always be
  split.
- Smaller transactions are easier for a human to check.
- The goal fits in one value. The byte limit is needed because a Polish letter
  takes 2 bytes and an emoji 4 or more.

## Cost and limits

- Larger work must be split into several transactions. A crash between them leaves
  only part done.
- The list of keys of a large transaction does not fit in one history entry, hence
  the amendment in decision 0006.
