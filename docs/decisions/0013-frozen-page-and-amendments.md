# 0013: Frozen page and amendments

Date: 2026-12-22 · Status: accepted

Number 0012 is taken by the decision from card CD-009.

## Context

`docs/PROJEKT.md` does not say how entries lie inside a page. The first version
of CD-005 has a simple layout that wastes space:

- every entry repeats the whole key, although neighbouring keys usually start the
  same (`_history/00000…`, for example),
- every entry takes 6 bytes of overhead, and some of it can be computed,
- with keys appended in order, as in goal history, pages stay half empty.

Every extra page means more writing at a checkpoint and a longer startup, because
startup checks the whole tree (decision 0010).

## Considered

- **A. Current layout, full pages when appending.** The least work, but keys still
  repeat.
- **B. Frozen page and amendments.** A tight layout, assembled once at a
  checkpoint.
- **C. A tree with buffers (Bε-tree).** Changes wait on higher pages too. On a
  4 KB page a buffer holds only the 3 largest entries, and correctness after a
  crash is harder to prove.

Number of leaves in the simulation (a model on invented data, not an engine
measurement; for B, batches of 1000 changes):

| Data | Today | A | B |
|---|---|---|---|
| History, 100 thousand entries | 3125 | 1640 | 1136 |
| Small values, random order, 100 thousand | 1609 | 1616 | 1051 |
| Values 400 B, random order, 30 thousand | 4647 | 4972 | 4788 |

## Decision

Variant B. It consists of two parts, which are built separately.

### 1. Page body layout (CD-005)

Positions are counted from the beginning of the page body, numbers are
little-endian, `n` is the number of entries from the header. The page header from
CD-004 does not change.

| Order | Leaf | Internal page |
|---|---|---|
| 1 | shared prefix length (`u8`) | the same |
| 2 | shared prefix of keys | the same |
| 3 | `n` times: entry end (`u16`) and remaining key length (`u8`) | `n` times: entry end (`u16`) |
| 4 | entries: remaining key, value | entries: remaining key, child number (`u64`) |
| 5 | zeros to the end of the page | the same |

- An entry starts where the previous one ends, and the first right after part 3.
  The value length therefore follows from computation and does not need to be
  stored.
- The shared prefix is always as long as possible. The same entries therefore
  always give the same bytes, and the tree check can rebuild the page again and
  compare.
- On an internal page the first key is empty and does not count toward the shared
  prefix.
- **Short separators.** When splitting a leaf, the higher page gets only as many
  initial key bytes as needed to distinguish the left page from the right one.

Example: `client/1` = `69` and `client/2` = `120` take 21 bytes instead of 33
(`17,1` is the entry end and remaining key length).

```text
7 │ client/ │ 17,1 │ 21,1 │ 1 69 │ 2 120 │ zeros…
```

**Split.** We choose the place where the larger of the two pages is smallest.
After adding one entry, two pages always suffice:

- A new key from the middle of a page has the same shared prefix as its neighbours.
  The page grows only by that entry, so after a split it fits roughly half.
- The shared prefix can shorten only when the new key lands at the very beginning
  or end. Even then the split is good: the new entry gets its own leaf, and old
  entries fit as before.
- An internal page must have at least 2 children, so there the new entry leaves
  together with a neighbour.

### 2. Amendments next to the page (CD-006)

- The leaf page in memory does not change. Changes wait next to it, ordered by
  keys. A read looks first in the amendments, then at the page, and a scan merges
  both sources.
- A checkpoint assembles every changed page once, from leaves upwards. Internal
  pages have no amendments, because they change only during that assembly.
- When entries do not fit on one page, they are split in half until each part fits.
  Exception: if all changes lie after the last old key and take at least half a
  page, pages are filled one after another to the end.
- New pages are created separately and enter the tree at the end, so an error
  changes nothing.
- Amendments vanish on a crash, but the journal recreates them (from CD-011). The
  guarantees in `docs/PROJEKT.md` do not change.
- Deletion (CD-007) is an amendment "this key is absent". It disappears at the
  nearest assembly and never reaches the data file. These are not the "deleted"
  markers that decision 0010 rejected, because those would stay on disk until
  rebuilding.
- When the cache (CD-008) evicts a page with amendments, it first assembles it.

## Why

- Fewer pages means less writing, reading and a shorter startup.
- Copy-on-write (decision 0005) already writes a changed page in a new place, so
  assembling it from scratch breaks nothing and lets entries be packed tightly.

## Cost and limits

- **Exception to the plan.** `docs/PLAN.md` excludes compression from the MVP. The
  exception covers only the shared prefix and short separators. Values are not
  compressed.
- With long values there is almost no gain.
- A key no longer lies on the page in one piece, so a scan must join it and returns
  a copy. In the first measurement (macOS, tree in memory) a scan took 0.03–0.05 µs
  per entry instead of about 0.01 µs, and reading one key took the same as before,
  only with 400 B values about 20% longer. Full comparison: CD-018.
- Until CD-006 every insert still assembles the page from scratch, and history
  fills pages halfway. An insert takes 4–8 µs instead of 1–2 µs. Until then the
  tree is only in memory.
- The format version stays `1`, because there are no data files yet.
