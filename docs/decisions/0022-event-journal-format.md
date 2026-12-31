# 0022: Engine event journal

Date: 2026-12-31 · Status: accepted

## Context

[Decision 0003](0003-event-player-instead-of-live-visualizer.md) makes the event
journal the contract between the engine and the player (CD-022). CD-021 asks for a
versioned format, the same file from the same seed, and no noticeable cost when
recording is off.

## Options

- **A.** The engine reports transactions and recovery; a wrapper around the disk
  gate reports writes and `fsync`.
- **B.** The engine reports everything.
- **C.** Only the disk wrapper. It cannot see goals or confirmations.

## Decision: B

1. The engine reports every event itself. Recording is off unless the caller
   passes a recorder in `Options`; off means one `Option` check per event.
2. The engine only collects events in memory. The caller saves them, so the engine
   does not touch any file outside the disk gate.
3. The file is JSON Lines. The first line is
   `{"format":"crashdb-events","version":1}`, every next line is one event with a
   consecutive number `n` and a type `event`.
4. Events:
   - transactions: `begin` (goal), `change` (key, value), `refused` (reason),
     `unknown` (the disk failed during commit, the outcome is not known),
     `confirmed` (transaction number);
   - disk: `journal_write`, `page_write` (page number, kind, keys), `page_clear`,
     `superblock_write`, `mark_write`, `truncate`, `sync` (file);
   - cache: `page_load`, `page_evict`;
   - steps: `checkpoint_start`, `checkpoint_end`, `open`, `replayed`
     (transaction number), `open_end`;
   - `crash`, added by the scenario that cuts the power, because a killed engine
     cannot report it.
5. Events hold no clock time, journal identifier or checksum. These differ between
   runs with the same seed.
6. A write, truncate or `fsync` is reported before the call, so one cut by a
   crash or an error is still in the journal.
7. A test counts writes and `fsync` calls on the simulated disk and compares them
   with the recorded events, so a write site without an event fails.

## Cost and limits

- Every new write site in the engine must also report an event.
- Keys, values and goals appear in the file in plain text. Recordings are meant
  for test data.
- Keys and values are bytes. Valid UTF-8 is written as a string, anything else as
  `{"hex":"..."}`.
- Changing the meaning of a field or removing one raises `version`.
