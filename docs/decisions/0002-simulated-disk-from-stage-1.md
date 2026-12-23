# 0002: Simulated disk for crash tests from stage 1

Date: 2026-12-20 · Status: accepted

## Context

The main promise of crashdb: committed data survives a crash. Testing by killing
the process (`kill -9`) does not prove it: the operating system keeps running and
writes to disk everything the program left in its buffer. Such a test passes even
when the code is missing `fsync` before confirming a transaction. A real power
cut cannot be repeated in CI.

## Considered

- **A: only `kill -9`.** Cheap, but it misses a missing `fsync`, cut-off pages and
  writes in a different order.
- **B: simulated disk from stage 1.** Detects all three kinds of errors from the
  beginning of the project.
- **C: simulated disk from stage 4.** The same strength of proof, but it requires
  reworking code from stages 1–3, and write errors show up late.
- **D: an off-the-shelf tool (LazyFS).** No own simulation code, but it works only
  on Linux and it is harder to reproduce a given scenario.

## Decision

Option B. The engine reaches the disk only through one gate (write, read,
`fsync`). In the demo, a real file is behind the gate; in tests, a simulated disk
in memory. On the "crash" command the simulated disk drops unsynchronised writes,
may cut a page in half and change the order of writes. Every scenario follows
from one random seed, so it can be reproduced with one command. At the end there
is a small `kill -9` test on a real file.

## Why

Without a simulated disk, the result "1000 crash scenarios, 0 errors" in the README
could be green despite a broken promise. That would contradict the principle
"evidence instead of assurances".

## Cost and limits

- About 6–10 h of extra work (estimate). I accept it because AI writes the code.
- The simulation is only as good as our description of disk behaviour. A disk that
  lies about completing `fsync`, and the difference between `fsync` and
  `F_FULLFSYNC` on macOS, are beyond its reach; separate code and a test on a real
  file handle them.
- The simulated disk only checks data protection. The protection itself comes from
  the WAL, `fsync` before confirming and recovery after restart.
