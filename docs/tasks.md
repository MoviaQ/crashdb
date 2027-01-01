# crashdb — task cards

Requirements for an implementer who does not know earlier conversations. Status
and owner are only in [KANBAN.md](../KANBAN.md). Rules of how the database works
are in the [project document](PROJEKT.md); a card does not repeat them, it only
points to a section.

## Common acceptance

1. Take one task in the board. Do not add features from later cards.
2. Tests are written together with code and cover error cases too, not only
   successful ones.
3. Formatting, linter and all tests pass locally and in CI.
4. The engine reaches the disk only through the gate from CD-002.
5. Write evidence and limitations in the board. Also write what was not checked.
6. When code and the project document disagree, stop and report it.

---

## CD-001

**Rust project skeleton and CI** · 🟢 Easy

**Why:** from day one every change is checked automatically.

**Requirements:**
- A Rust project: a library with the engine and a separate small program.
- GitHub Actions: `cargo fmt --check`, `cargo clippy` with warnings as errors,
  `cargo test`, on Linux and macOS.
- `AGENTS.md` with working rules in the repo and checking commands.

**Acceptance:** CI is green, and a deliberately broken test stops it.

## CD-002

**Disk gate and a real file** · 🟡 Medium · after CD-001

**Why:** one place through which the engine touches the disk. Thanks to this,
tests can substitute a simulated disk
([decision 0002](decisions/0002-simulated-disk-from-stage-1.md)).

**Requirements:**
- Operations: read, write, `fsync`, truncate file, length, create file.
- A version on a real file. On macOS durable write via `F_FULLFSYNC`.
- Creating a file is durable, together with the directory entry.
- Every disk error returns to the caller, nothing is swallowed.

**Acceptance:** tests of writing and reading on a real file; a CI check that the
rest of the engine does not use files bypassing the gate.

## CD-003

**Simulated disk** · 🔴 Hard · after CD-002

**Why:** it lets us cut power at any moment and repeat it down to the byte.

**Requirements:**
- Writes without `fsync` may after a crash disappear, be cut short or survive in
  a different order. This includes truncating and creating a file too.
- Writes after `fsync` always survive.
- A crash at a chosen operation, also during a write and `fsync`.
- On request: an operation error and corruption of already written data.
- Everything follows from one seed.

**Acceptance:** the same seed gives the same result. A separate test shows every
kind of crash. A small example program without `fsync` gets caught losing data.

## CD-004

**Page and superblock format** · 🟡 Medium · after CD-001

**Why:** it sets how data looks on disk and how to recognise damage.

**Requirements:** fields from [section 3](PROJEKT.md#3-what-lies-on-disk);
choosing the valid superblock with the higher generation; refusal on an unknown
format version.

**Acceptance:** writing and reading give the same result for random data.
Changing any single bit is detected. Random bytes never crash the program.

## CD-005

**B+ tree: insert, read, scan** · 🔴 Hard · after CD-004

**Why:** fast key lookup.

**Requirements:** insert, overwrite, read, range scan, splitting full pages; keys
and values at maximum sizes from [decision 0009](decisions/0009-size-limits.md).

**Acceptance:** random operations give the same results as a plain in-memory map
(the model). After every series the tree structure is checked. 100 thousand keys
pass.

## CD-006

**Copy-on-write, checkpoint and reopening** · 🔴 Hard · after CD-003 and CD-005

**Why:** the old version of data stays whole until the new one is safe
([decision 0005](decisions/0005-copy-on-write-page-writes.md)).

**Requirements:** steps 1–4 and 6 from [section 4](PROJEKT.md#4-checkpoint)
(the journal comes in CD-011); steps 1–2 from
[section 5](PROJEKT.md#5-startup-after-a-crash); creating a new database resilient
to a crash; amendments next to pages and assembling them once at a checkpoint,
with full pages when appending
([decision 0013](decisions/0013-frozen-page-and-amendments.md), part 2).

**Acceptance:** a crash at every disk operation of a checkpoint leaves either a
full old version or a full new version. 100 thousand keys survive closing and
opening. With repeated changes the file does not grow without end.

## CD-007

**Deleting from the tree** · 🟡 Medium · after CD-006

**Why:** needed by users and by goal history, which removes old entries.

**Requirements:** [section 7](PROJEKT.md#7-deletion); an empty leaf disappears and
its page returns to use after a checkpoint.

**Acceptance:** tests with the model cover deletion, also down to an empty
database. Adding at the end and deleting from the beginning, as in history, does
not grow the file without end.

## CD-008

**Page cache** · 🟡 Medium · after CD-006

**Why:** a database larger than memory still works, and frequent reads are fast.

**Requirements:** a fixed number of slots; a changed page evicted from memory
goes to a new place, never onto a page from a saved version; a page in use is not
evicted.

**Acceptance:** with a very small cache results agree with the model, and the
crash tests from CD-006 still pass.

## CD-009

**Decision: agent request format and language of names** · 🟢 Easy · Maciej + AI

**Why:** this is the project's differentiator, and we had not yet decided what a
request looks like.

**To decide:** the shape of a request with goal and condition; the shape of
answers and refusals; Polish or English names (for example `_historia` or
`_history`).

**Acceptance:** note 0012 with examples of a request, an answer and a refusal,
approved by Maciej.

## CD-010

**Journal format and reading it** · 🟡 Medium · after CD-003 and CD-004

**Why:** the journal is where a change becomes durable.

**Requirements:** records from [section 3](PROJEKT.md#3-what-lies-on-disk),
including the journal identifier and the "confirmed through N" field; stopping at
the first damage and scanning the rest from
[section 5](PROJEKT.md#5-startup-after-a-crash).

**Acceptance:** a journal cut at every possible byte never gives a false record.
A record hidden in a key's value is not accepted as real.

## CD-011

**Transactions: goal, condition, limits, replay** · 🔴 Hard · after CD-007, CD-008, CD-009 and CD-010

**Why:** the main promise "all or nothing" is created here.

**Requirements:**
- The flow from [section 2](PROJEKT.md#2-how-a-write-flows), for now with one
  transaction per group.
- Goal, condition, limits and the "require goal" setting
  ([0004](decisions/0004-goal-and-condition-in-mvp.md),
  [0007](decisions/0007-goal-at-begin-and-require-goal-setting.md),
  [0009](decisions/0009-size-limits.md)). A refusal always says why.
- Journal replay and a full checkpoint with journal shortening. Until CD-012 the
  database does not yet detect every loss of confirmed data.
- Choosing the checkpoint moment from a measurement, with the reason recorded.
- After an `fsync` error the database does not accept writes.
- Creating a database refuses when the journal already exists, even if `data.db`
  was empty ([decision 0014](decisions/0014-data-file-layout.md)).

**Acceptance:** a crash at every disk operation: confirmed data survives in full,
unfinished data is either whole or absent. This includes crashes during recovery.

## CD-012

**Confirmation mark and refusal to start** · 🔴 Hard · after CD-011

**Why:** the database does not silently lose confirmed data when the disk breaks
([decision 0008](decisions/0008-corrupt-journal-and-confirmation-mark.md)).

**Requirements:** a `data.mark` file written in the background; a durable mark
before shortening the journal; the P and R rule from
[section 5](PROJEKT.md#5-startup-after-a-crash).

**Acceptance:** every row of the table from section 5 has a test. An ordinary
crash never causes a refusal to start. A corrupt newer superblock after shortening
the journal does.

**From the CD-011 review:** today the journal is loaded into memory in full, so a
very large corrupt file can exhaust memory. Read it in chunks and limit the number
of changes collected before `Commit` to the transaction limit.

## CD-013

**Goal history** · 🟡 Medium · after CD-011

**Why:** it answers the question "why is this value like this"
([decision 0006](decisions/0006-goal-history-in-the-database.md)).

**Requirements:** [section 6](PROJEKT.md#6-goal-history); history length limit;
refusal to write under history keys; a question about the last change of a key.

**Acceptance:** after a crash history is identical to history without it. A
transaction with 1000 changes has the full list of keys. A missing entry gives an
explicit answer.

## CD-014

**Command-line program (CLI)** · 🟡 Medium · after CD-012, CD-013 and CD-029

**Why:** for the first time you can use the database yourself.

**Requirements:** create a database, read, write with goal and condition, delete,
scan, key history, check the database and change settings; format from note 0012.

**Acceptance:** tests run the real program. Maciej goes through a short
instruction step by step and sees the described results.

## CD-015

**1000 crash scenarios in CI** · 🔴 Hard · after CD-012 and CD-013

**Why:** the main proof of the project.

**Requirements:** the model and table of crash moments from
[section 8](PROJEKT.md#8-how-we-will-prove-it); random transactions, crashes and
successive startups; a separate series with disk corruption; a report with the
number of scenarios and seeds; one command repeats a given scenario.

**Acceptance:** at least 1000 scenarios in CI without an error. The report shows
that every moment from the table really occurred.

## CD-016

**Tests of the tests themselves** · 🟡 Medium · after CD-015

**Why:** "0 errors" is proof only when the tests can find an error.

**Requirements:** deliberately broken engine versions, available only in tests,
including: without `fsync` before the answer, superblock before pages, journal
shortened too early, old pages returned too early, omitted checksum.

**Review findings for [PR #66](https://github.com/MoviaQ/crashdb/pull/66), merged
on 2026-12-26 with these still open:**
- CI must still compile and test the engine without `test-breakage`; today every
  step in `scripts/check.sh` uses `--all-features`.
- Keep `breakage::armed()` available in every build, returning `false` without the
  feature, so the duplicated `cfg` branches and the three `omit_checksum` copies go.
- Do not exclude mutants by line number in `.cargo/mutants.toml`. (Done in
  CD-054: the three `omit_checksum` line-number exclusions were removed by
  inlining the `cfg` check like `db.rs`; `replace sync_file` was narrowed to
  `sync_file_macos`, which is compiled only on macOS while `cargo mutants` runs
  on Ubuntu CI. `disk::tests::sync_file_rejects_a_pipe` checks that the OS sync
  syscall is invoked, not real power-loss durability.)
- A new scenario test must not become flaky when it forgets the global lock.

**Acceptance:** tests detect every broken version, and the report gives the seed.

## CD-017

**Killing the process on a real file** · 🟡 Medium · after CD-014

**Why:** it checks the real program and system, not only a simulation.

**Requirements:** `kill -9` at random moments of writing, restarting and comparing
with the list of confirmed transactions.

**Acceptance:** a series of kills on Linux and macOS without data loss. The report
says explicitly that this test does not check power loss.

## CD-018

**Benchmark against SQLite and LMDB** · 🟡 Medium · after CD-016

**Why:** a point of reference before optimising
([decision 0011](decisions/0011-performance-goal-and-group-commit.md)).

**Requirements:** the same data, hardware and write durability in all databases,
with settings written down; commits with 1, 8 and 50 threads, reads, scans and
startup time; several repetitions with spread.

**Acceptance:** a report from one command, with places where we lose and pointing
out what the database spends the most time on.

## CD-019

**Group commit and a second measurement** · 🔴 Hard · after CD-018

**Why:** one `fsync` for many agents committing at once.

**Requirements:** grouping rules from
[decision 0011](decisions/0011-performance-goal-and-group-commit.md); the model
and crash tests extended with many threads and an interrupted group; new broken
versions, for example an answer before the group's `fsync`.

**Acceptance:** all tests from CD-015 and CD-016 pass. The report compares results
before and after and with SQLite. If the goal is not reached, the report says so
explicitly.

## CD-020

**Decision: React or plain JavaScript** · 🟢 Easy · Maciej + AI

**Why:** we postponed it until the player.

**Acceptance:** a note with the decision approved by Maciej.

## CD-021

**Engine event journal** · 🟡 Medium · after CD-019

**Why:** from it the player knows what happened inside
([decision 0003](decisions/0003-event-player-instead-of-live-visualizer.md)).

**Requirements:** opening a transaction with a goal, journal and page writes,
`fsync`, confirmations, checkpoint, crash and startup steps; a described format
with a version number; recording any scenario from a seed. When disabled it does
not slow the database down noticeably.

**Acceptance:** the same seed gives the same file, and the benchmark shows the
cost.

## CD-022

**Crash player on GitHub Pages** · 🔴 Hard · after CD-020 and CD-021

**Why:** it shows the promise to a person outside IT too.

**Requirements:** tree, pages, cache, journal and transactions with goals step by
step, with "next" and "back" buttons; real recordings from tests; works on a phone
and from the keyboard.

**Acceptance:** a browser test walks through the whole scenario. A person outside
IT understands the show in less than a minute (Maciej checks).

## CD-023

**README, one-command demo and recording** · 🟡 Medium · after CD-017 and CD-022

**Why:** this is what a person looking at the portfolio will see.

**Requirements:** guarantees, known gaps, test and benchmark results; a one-command
demo; a terminal recording shorter than a minute; every claim about other databases
checked in the source and linked.

**Acceptance:** the demo works on a freshly cloned repo, and all numbers in the
README come from reports.

## CD-024

**Strict CI for agent work** · 🟡 Medium · after CD-001

**Why:** agents write the code, so checking cannot rely on their word.

**Requirements:**
- Strict rules for all code: no crashing the program, swallowing errors, silent
  overflow and unexplained exceptions.
- Tests on Linux and macOS, coverage of at least 90% of lines and a check that
  tests catch deliberately broken code.
- Checking third-party libraries, document consistency and the workflows themselves.

The approval workflow and the Maciej-approval label requirement were removed in
`c9cfea1`.

**Acceptance:** every rule is checked with a deliberate defect. `CI OK` is green.

## CD-025

**File name validation in the disk gate** · 🟢 Easy · after CD-003

**Why:** `RealFs` and `SimDisk` must reject invalid file names the same way
([#11](https://github.com/MoviaQ/crashdb/issues/11)).

**Requirements:**
- In `validate_file_name` reject names containing `/` or a `\0` byte before
  `Path::components()` runs (which skips trailing `/` and `/.`).
- Tests for `"data.db/"`, `"data.db/."` and `"a\0b"` on `RealFs` and `SimDisk`.

**Acceptance:** both gates return `InvalidInput` for these names;
`scripts/check.sh` and `CI OK` are green.

## CD-026

**Sealing the CI gate and the macOS filter** · 🟢 Easy · after CD-024

**Why:** CI rules must not let disk-gate bypasses through or skip macOS tests for
platform changes ([#12](https://github.com/MoviaQ/crashdb/issues/12),
[#13](https://github.com/MoviaQ/crashdb/issues/13)).

**Requirements:**
- In `scripts/check-disk-gate.sh` detect spaces around `::` (e.g. `std :: fs`,
  `use std :: { fs };`, `fs :: read`) and `use ...::fs;` imports without a trailing
  `::`.
- Safe iteration over files in `check-disk-gate.sh` (resistant to spaces in names).
- New negative cases in `scripts/test-check-disk-gate.sh`.
- In `.github/workflows/ci.yml` extend the `macos` filter with
  `crates/crashdb/src/disk/.*` and `(^|/)Cargo\.toml`.

**Acceptance:** gate tests detect both bypasses; `scripts/check.sh` and `CI OK`
are green.

## CD-027

**Strict separator condition in `Tree::check`** · 🟢 Easy · after CD-005

**Why:** a corrupt internal page with a separator equal to the subtree's lower
bound must be reported right away, not only on an empty leaf
([#14](https://github.com/MoviaQ/crashdb/issues/14)).

**Requirements:**
- In `check_node` (`crates/crashdb/src/tree.rs`) require for `PageType::Internal`
  that `*key > subtree.lower` (strictly greater).
- A test detecting such an error on an internal page.

**Acceptance:** `Tree::check` points to the internal page; `scripts/check.sh` and
`CI OK` are green.

## CD-028

**Updating `README.md` and card CD-024** · 🟢 Easy · after CD-005

**Why:** documentation must match the current state of `main`
([#15](https://github.com/MoviaQ/crashdb/issues/15)).

**Requirements:**
- Update the `Status` section in `README.md` (next: CD-006 and CD-010).
- In card CD-024 (`docs/tasks.md`) fix the outdated mention of the
  Maciej-approval label (removed in `c9cfea1`).

**Acceptance:** `python3 scripts/check_repo.py` returns 0 errors.

## CD-029

**Database file lock** · 🟡 Medium · after CD-006

**Why:** two programs that open the same database at once can overwrite each
other's data ([decision 0014](decisions/0014-data-file-layout.md)).

**Requirements:**
- Creating and opening a database takes an exclusive lock before the first read
  and write of the file, for example with `File::try_lock`. It is held until the
  database is closed.
- When someone else holds the lock, the attempt fails immediately with an error
  saying the database is already open. Nothing is written.
- The lock goes through the disk gate. The simulated disk has it too and releases
  it after a crash.

**Acceptance:** a second open and a second create are rejected on the simulated
disk and on a real file, also from a separate process. After closing the database
and after `kill -9` the database opens right away. Tests work on Linux and macOS.

## CD-030

**Translating the repository into English** · 🟡 Medium · after CD-029

**Why:** the project is international
([decision 0012](decisions/0012-agent-request-format.md)).

**Requirements:** README, documents, `AGENTS.md`, cards, comments, error messages,
package descriptions, test names and messages, scripts and CI. No changes in
behaviour or the on-disk format. `KANBAN.md` stays in Polish (Maciej, 2026-12-23).

**Acceptance:** `scripts/check.sh` passes, and a search for Polish characters and a
review find no Polish text outside `KANBAN.md`. `reports/` may be removed or
translated.

## CD-031

**Core database, mark and disk correctness** · 🔴 Hard

**Why:** a commit error and a failed mark sync can leave reads and metadata
inconsistent, history settings do not remove old entries, and every open fsyncs
the directory ([#38](https://github.com/MoviaQ/crashdb/issues/38),
[#39](https://github.com/MoviaQ/crashdb/issues/39),
[#40](https://github.com/MoviaQ/crashdb/issues/40),
[#41](https://github.com/MoviaQ/crashdb/issues/41)).

**Requirements:**
- A failed apply or `mark.advance` must never expose a partially applied
  transaction or stale `last_tx`/`last_lsn`/`journal_len` (issue #38).
- An earlier failed background mark sync must stop the next commit before its
  journal write (`ReadOnly`, nothing written); protect the failure race; retry
  or report the mark on close; align `Mark::load` mixed damaged/unreadable slots
  with decision 0018 (issue #39).
- `history_len = 0` disables queries; lowering or zeroing removes entries
  outside the window; settings changes are validated and persisted atomically
  (issue #40).
- Remove the per-open directory sync from `RealFs::open`; keep it on create
  (issue #41).
- Tests cover every fixed failure path (including the newly covered cases in
  issue #38 and #39) and no on-disk format changes without an approved decision.

**Acceptance:** new regression tests fail on the old code and pass on the fix;
`scripts/check.sh` and `CI OK` are green.

## CD-032

**Tree and store verification and checkpoint cost** · 🟡 Medium

**Why:** `check()` trusts cached pages and skips generation checks, node helpers
accept malformed input, and every checkpoint allocates a free-id list for all
page slots ([#42](https://github.com/MoviaQ/crashdb/issues/42),
[#43](https://github.com/MoviaQ/crashdb/issues/43)).

**Requirements:**
- `Tree::check` reads every reachable page from disk, checks page generation
  against the superblock, and detects disk corruption of cached pages; fix
  `Node::count_while` for `is_lt` on an empty key; validate sorted entries in
  the page builder (issue #42).
- Avoid building or scanning the entire page-slot range when no rebuild happens;
  iterate free ids lazily or reuse a free-page structure (issue #43).
- Add regression tests for cached-page corruption, generation checks, empty-key
  count, unsorted input, and a no-change checkpoint.

**Acceptance:** new tests fail on the old code and pass on the fix;
`scripts/check.sh` and `CI OK` are green.

## CD-033

**CLI protocol correctness and test rigor** · 🟡 Medium

**Why:** the default scan fails with `not_text` after any goal write, exit codes
are inconsistent, CLI robustness panics, request validation has silent gaps, and
the mark warning is dropped ([#44](https://github.com/MoviaQ/crashdb/issues/44),
[#45](https://github.com/MoviaQ/crashdb/issues/45),
[#46](https://github.com/MoviaQ/crashdb/issues/46),
[#47](https://github.com/MoviaQ/crashdb/issues/47),
[#50](https://github.com/MoviaQ/crashdb/issues/50),
[#55](https://github.com/MoviaQ/crashdb/issues/55)).

**Requirements:**
- Decide and implement the text-scan behaviour for non-UTF-8 entries so a normal
  database can be scanned; if the response format changes from decision 0012,
  ask Maciej first (issue #44).
- One documented exit-code contract for every `ok: false` response; non-UTF-8
  args and broken pipes do not panic; O(1) ISO-8601 conversion (issues #45, #46).
- Reject `if_absent: false` and empty `changes`; correct duplicate-key handling
  including surrogate escapes; keep `condition_failed` fields consistent for
  binary values (issue #47).
- Report `mark_problem` in CLI output (issue #50).
- Parse JSON in tests and cover all error codes and argument cases (issue #55).

**Acceptance:** `crates/crashdb-cli/tests/cli.rs` parses exact JSON responses and
covers all branches; new tests fail on the old code; `scripts/check.sh` and
`CI OK` are green.

## CD-034

**CLI input and usage corrections** · 🟢 Easy · after CD-033

**Why:** requests cannot be passed via stdin/file and usage/dispatch has several
traps ([#48](https://github.com/MoviaQ/crashdb/issues/48),
[#49](https://github.com/MoviaQ/crashdb/issues/49)).

**Requirements:**
- Accept the JSON request from stdin (`-` or omitted argument) and/or a file
  option; test a maximum-size transaction (issue #48).
- Add `--help`/`-h` (exit 0), document all fields/options, support `--` and flags
  before or after operands, create the database directory when missing, and send
  human diagnostics/usage to stderr with the agreed exit codes (issue #49).

**Acceptance:** CLI tests cover stdin, large request, help, dispatch edge cases,
bad flags, create on a new directory, and stdout/stderr separation;
`scripts/check.sh` and `CI OK` are green.

## CD-035

**Scripts and CI checks hardening** · 🟢 Easy

**Why:** the disk-gate script fails open on a missing directory, the macOS test
filter misses platform-sensitive tests, and helper scripts leak or mis-parse
([#51](https://github.com/MoviaQ/crashdb/issues/51),
[#52](https://github.com/MoviaQ/crashdb/issues/52),
[#53](https://github.com/MoviaQ/crashdb/issues/53)).

**Requirements:**
- `check-disk-gate.sh` fails when the source directory is missing/empty or
  `disk.rs` is absent; clarify and enforce the rule scope for examples/tests
  (issue #51).
- Extend the macOS trigger filter to platform-sensitive test files and make the
  decision step fail closed (issue #52).
- Fix the `mktemp` trap leak in `scripts/check.sh` and the `prose()` parser in
  `scripts/check_repo.py`; add negative/unit tests (issue #53).

**Acceptance:** negative tests for the gate and repo checker pass;
`scripts/check.sh` and `CI OK` are green.

## CD-036

**Test suite hardening** · 🟡 Medium · after CD-031 and CD-032

**Why:** kill tests assert too little and are timing-fragile, test helpers can
mask scan order violations, and several engine edge cases are untested
([#54](https://github.com/MoviaQ/crashdb/issues/54),
[#56](https://github.com/MoviaQ/crashdb/issues/56)).

**Requirements:**
- Kill tests compare exact expected key/value pairs, assert whole-or-absent for
  the killed transaction, check integrity after restart, fail on early child
  exit, and use randomized/seeded kill moments (issue #54).
- Test helpers return errors on order violations before mutating models; remove
  hardcoded disk-operation offsets; fix `SimDisk::corrupt` after failed sync and
  the "same content" test; add bounded random scans with deletes/overwrites and
  the missing engine edge cases (issue #56).

**Acceptance:** tests pass reliably across repeated runs; `scripts/check.sh` and
`CI OK` are green.

## CD-037

**History query performance** · 🟡 Medium · after CD-031

**Why:** `history(key)` can scan the whole history window per query
([#57](https://github.com/MoviaQ/crashdb/issues/57)).

**Requirements:**
- Measure worst-case lookup time; choose a bounded lookup (index, in-memory
  structure or bounded scan). Any on-disk format change needs a decision
  approved by Maciej before implementation.
- Add tests/benchmarks for missing keys, old keys, and many changes per
  transaction; document the trade-off.

**Acceptance:** measurement before/after shows the bound; tests and
`scripts/check.sh` pass; `CI OK` is green.

## CD-038

**Library API ergonomics** · 🟡 Medium · after CD-031

**Why:** `Transaction` accepts unbounded input until commit, reads need
`&mut self`, and `wal::read` collects the whole journal
([#58](https://github.com/MoviaQ/crashdb/issues/58)).

**Requirements:**
- Validate transaction limits early (or return checked methods), add
  `len`/`is_empty`/`goal` accessors and `Condition` convenience constructors
  (issue #58).
- Make `wal::read` bounded/streaming or document it as test-only; fix the
  reserved-offset diagnostic; add `Send`/`Sync` assertion tests and decide on
  concurrent read access if needed (issue #58).

**Acceptance:** tests cover early validation and WAL helper bounds;
`scripts/check.sh` and `CI OK` are green.

## CD-039

**README status and CLI quickstart** · 🟢 Easy · after CD-033

**Why:** `README.md` shows stale stages and no CLI instructions
([#59](https://github.com/MoviaQ/crashdb/issues/59)).

**Requirements:**
- Update the `Status` section: stages done, merged tasks, next work (issue #59).
- Add a short CLI quickstart with create, JSON requests, scan/history, check,
  settings and the exit-code contract; link decisions and limitations; keep
  `python3 scripts/check_repo.py` at 0 errors (issue #59).

**Acceptance:** README matches `main` and the cards; repo checks pass.

## CD-040

**CLI defects found after CD-033** · 🟡 Medium · after CD-033

**Why:** the review of [PR #65](https://github.com/MoviaQ/crashdb/pull/65) on
2026-12-26 found defects that remain on `main`.

**Requirements:**
- A refusal must not exit 0 when the reader closes stdout (reproduced: exit 1
  normally, 0 with `| true`). Decision 0012 contradicts itself here; changing it
  needs Maciej's approval.
- `scan` must not show or count the internal history header `_history/<tx>/0000`
  (reproduced: after 20 writes with a goal, 12 headers shown, `skipped` = 8).
- Cover the `cargo mutants` misses from PR #65 (it was merged before `CI OK` and
  `Test quality` finished; both failed).
- Check and fix or reject: the `data.mark` warning may be lost when the checkpoint
  on open fails; decision 0012 promises `not_text` for `history`; a repeated JSON
  key is reported as "Bad JSON".

**Acceptance:** a test fails before each fix and passes after it; `CI OK` is green.

## CD-041

**Faster point reads** · 🔴 Hard · after CD-018

**Why:** crashdb does 147 thousand point reads per second, SQLite 319 thousand and LMDB 1.18 million. Numbers are medians from the
[CD-018 report](benchmarks/2026-12-26-cd-018.md) (macOS, M2 Pro).

**Requirements:**
- Profile first and record where the time goes before changing code; 93% of the
  measured time is outside disk calls.
- Keep the guarantees of [PROJEKT.md](PROJEKT.md). A change of a guarantee or of
  the on-disk format needs a decision approved by Maciej before implementation.
- Cover missing keys and data larger than the page cache with tests.

**Acceptance:** `scripts/bench.sh` before and after on the same machine shows the
gain without a loss in the other measures; the goal is to be no slower than
SQLite, and if that is not reachable, the report says why and Maciej decides;
`scripts/check.sh` and `CI OK` are green.

## CD-042

**Faster full scan** · 🔴 Hard · after CD-018

**Why:** a scan of 100 thousand entries takes 39 ms, against 9 ms in SQLite and 1.1 ms in LMDB. Numbers are medians from the
[CD-018 report](benchmarks/2026-12-26-cd-018.md) (macOS, M2 Pro).

**Requirements:**
- Profile first and record where the time goes before changing code; 93% of the
  measured time is outside disk calls.
- Keep the guarantees of [PROJEKT.md](PROJEKT.md). A change of a guarantee or of
  the on-disk format needs a decision approved by Maciej before implementation.
- Keep scan results and order unchanged, covered by the model tests.

**Acceptance:** `scripts/bench.sh` before and after on the same machine shows the
gain without a loss in the other measures; the goal is to be no slower than
SQLite, and if that is not reachable, the report says why and Maciej decides;
`scripts/check.sh` and `CI OK` are green.

## CD-043

**Faster startup** · 🔴 Hard · after CD-018

**Why:** opening the database and the first read take 123 ms, against 1 ms in SQLite
and 0.35 ms in LMDB. Numbers are medians from the
[CD-018 report](benchmarks/2026-12-26-cd-018.md) (macOS, M2 Pro).

**Requirements:**
- Profile first and record where the time goes before changing code; 76% of the
  startup time is outside timed disk calls and its cause is not known yet.
- Keep the guarantees of [PROJEKT.md](PROJEKT.md). A change of a guarantee or of
  the on-disk format needs a decision approved by Maciej before implementation.
- Keep recovery checks: all crash and damaged-file tests pass unchanged.

**Acceptance:** `scripts/bench.sh` before and after on the same machine shows the
gain without a loss in the other measures; the goal is to be no slower than
SQLite, and if that is not reachable, the report says why and Maciej decides;
`scripts/check.sh` and `CI OK` are green.

## CD-044

**Tree page validation after a walk, leaf depth and bounded scan end** · 🟡 Medium · after CD-043

**Why:** after a full tree walk (`check`, first checkpoint) pages loaded without a
cache hit skip generation and layout/key-range checks; fast startup accepts leaves
at different depths; a bounded scan loads the next leaf past `end` and can fail on
damage outside the range ([#79](https://github.com/MoviaQ/crashdb/issues/79),
[#80](https://github.com/MoviaQ/crashdb/issues/80),
[#81](https://github.com/MoviaQ/crashdb/issues/81)).

**Requirements:**
- Enforce `page.generation <= superblock.generation` on every disk page read,
  including after `Tree::walk`; check layout/limits/range for pages not yet
  validated in that mode (issue #79).
- Record the first leaf depth during fast startup and reject a different depth in
  the incremental check, matching `verify_tree` (issue #80).
- Stop `Scan::load_next_leaf` before loading a child whose lower bound is outside
  `end`, and finish the scan when an inclusive `end` key is emitted (issue #81).
- Add the regression tests described in the issues; keep the guarantees of
  [PROJEKT.md](PROJEKT.md) and the on-disk format unchanged.

**Acceptance:** each issue's reproduction test fails before and passes after the
fix; `scripts/check.sh` and `CI OK` are green.

## CD-045

**Store superblock validation and interrupted-creation detection** · 🟡 Medium · after CD-042

**Why:** `Store::open_unwalked` accepts a superblock whose root/page count is
invalid, so `Database::open` and `commit` succeed before a read fails; detection of
interrupted creation accepts foreign bytes in the setting/reserved area and lets
`create` overwrite a non-creation file
([#82](https://github.com/MoviaQ/crashdb/issues/82),
[#83](https://github.com/MoviaQ/crashdb/issues/83)).

**Requirements:**
- Validate `page_count >= NEW_PAGE_COUNT` and
  `(FIRST_PAGE_ID..page_count).contains(&root_page_id)` in `Store::open_unwalked`,
  with `Database::open_with` regression tests (issue #82).
- Restrict `Head::is_unfinished` to the exact variable superblock fields, require
  valid `require_goal`/zero reserved bytes and expected fixed headers, and test that
  `Store::create` refuses such files (issue #83).
- Keep decision 0014 and the on-disk format unchanged.

**Acceptance:** tests reproduce both issues before and pass after the fixes;
`scripts/check.sh` and `CI OK` are green.

## CD-046

**WAL replay invariants and LSN exhaustion** · 🟢 Easy · after CD-043

**Why:** replay accepts checksum-valid transactions with reserved `_history/` keys,
duplicate keys or a missing required goal that `commit` forbids; `LsnExhausted`
reports the next record's LSN instead of the exhausted previous one
([#84](https://github.com/MoviaQ/crashdb/issues/84)).

**Requirements:**
- Validate replayed transactions with the same invariants as `Transaction::validate`
  and return `InconsistentJournal` with the record LSN (issue #84).
- Store the exhausted previous LSN in `LsnExhausted` (or make field/message
  consistent) and add a test where the next LSN differs from `u64::MAX`.
- Do not change the journal format.

**Acceptance:** reproduction tests fail before and pass after the fix;
`scripts/check.sh` and `CI OK` are green.

## CD-047

**Mark sync failures stop checkpoints and are not missed by `request`** · 🟡 Medium · after CD-043

**Why:** `Flusher::request` can miss a background mark-sync error racing with a
commit; `checkpoint()`/`close()` start a store checkpoint before discovering a
failed mark sync; mark repair writes and fsyncs the mark twice
([#85](https://github.com/MoviaQ/crashdb/issues/85)).

**Requirements:**
- Take `syncing` in `Flusher::request` around the failure check/send and add a
  concurrent failing-sync test (issue #85).
- Check `mark.check_sync()` before `store.checkpoint_with_settings` in
  `try_checkpoint`, stop writes on failure, and cover it with a `SimDisk` test.
- Remove the extra `mark.secure` after the open checkpoint on mark repair.
- Keep decision 0018 guarantees.

**Acceptance:** new tests fail before and pass after the fixes; `scripts/check.sh`
and `CI OK` are green.

## CD-048

**Bounded memory when `set_settings` purges history** · 🟡 Medium · after CD-031

**Why:** lowering `history_len` collects every entry outside the new window into
one `Vec` before deleting it, which can exhaust memory on a large valid database
([#86](https://github.com/MoviaQ/crashdb/issues/86)).

**Requirements:**
- Stream or chunk the purge with bounded memory while preserving atomic behavior
  and restore on store-checkpoint failure; document the chosen trade-off (issue
  #86).
- Add a test that exercises multiple chunks/large window and failure rollback.
- No on-disk format change; keep decision 0019 and the history guarantees.

**Acceptance:** test covers bounded purge and failure rollback; `scripts/check.sh`
and `CI OK` are green.

## CD-049

**CLI request validation before opening and input size cap** · 🟡 Medium · after CD-040

**Why:** an invalid request opens/repairs the database before structural validation
(writing to disk despite decision 0012's "nothing was written" rule), and stdin or
`--file` input is read without any size limit
([#87](https://github.com/MoviaQ/crashdb/issues/87),
[#88](https://github.com/MoviaQ/crashdb/issues/88)).

**Requirements:**
- Validate request structure in a pure function after JSON parsing and before
  `RealFs::new`/`Database::open`; keep database-dependent checks later (issue #87).
- Return `invalid_request` for malformed structure even when the directory is
  missing, without blocking on stdin first.
- Cap request input from stdin/file and return `invalid_request` when exceeded
  (issue #88); add tests for both.
- Update decision 0012 only if the size limit needs a documented value.

**Acceptance:** reproduction tests fail before and pass after; `scripts/check.sh`
and `CI OK` are green.

## CD-050

**CLI flag errors and `--version` placement** · 🟢 Easy · after CD-040

**Why:** a known flag without a positional argument is reported as an unknown
argument, and `--version`/`-V` is only recognized as the first argument despite the
usage text promising flags anywhere ([#89](https://github.com/MoviaQ/crashdb/issues/89)).

**Requirements:**
- Report the actual missing operand/unknown option instead of calling a known flag
  unknown (issue #89).
- Make `--version`/`-V` handling consistent with `--help` (document precedence) or
  state the sole-argument rule in usage; add parser tests.

**Acceptance:** new parser tests pass and usage matches behavior; `scripts/check.sh`
and `CI OK` are green.

## CD-051

**CI macOS filter, temp cleanup and Python requirement** · 🟢 Easy · after CD-043

**Why:** the macOS CI filter skips `checksum.rs`, benchmark platform files and check
scripts; `check-disk-gate.sh` leaks `$files.unsorted`; `check_repo.py` requires
Python 3.11+ while docs only say `python3`
([#90](https://github.com/MoviaQ/crashdb/issues/90),
[#91](https://github.com/MoviaQ/crashdb/issues/91)).

**Requirements:**
- Include platform-sensitive checksum/benchmark/script paths in the macOS filter
  and add the CD-016 note: at least one default-feature test/clippy step in
  `scripts/check.sh` (issue #90 and CD-016 card).
- Clean both temp files in `check-disk-gate.sh` and test the failure path (issue #91).
- Add a Python version check with a clear message plus docs, or a `tomllib`
  fallback; test it.
- Extend the filter/script tests.

**Acceptance:** filter table and script tests pass; `scripts/check.sh` and `CI OK`
are green.

## CD-052

**README status, decision 0007 and KANBAN duplicate sections** · 🟢 Easy · after CD-043

**Why:** README still calls CD-018 next work; decision 0007 contradicts decision
0019/PROJEKT on goal-less history; KANBAN has duplicate `Przegląd`/`Gotowe`
sections that `check_repo.py` does not detect
([#92](https://github.com/MoviaQ/crashdb/issues/92),
[#93](https://github.com/MoviaQ/crashdb/issues/93)).

**Requirements:**
- Refresh README status/merged list or mark it as pending CD-023 (issue #92).
- Reword decision 0007 (with Maciej's approval if it changes the decision) to match
  0019/PROJEKT; merge duplicate KANBAN sections and extend
  `scripts/check_repo.py` to reject duplicate status headings/order with a negative
  test (issue #93).

**Acceptance:** `python3 scripts/check_repo.py` reports 0 errors and new tests
reject duplicate headings; `scripts/check.sh` and `CI OK` are green.

## CD-053

**Benchmark fairness, metadata and cleanup** · 🟡 Medium · after CD-018

**Why:** benchmark timers include harness allocations, thread-count rows reuse one
growing database, LMDB map size is omitted from settings, the report filter hides
sync rows it describes, Linux CPU model is missing and failed runs leave data behind
([#94](https://github.com/MoviaQ/crashdb/issues/94),
[#95](https://github.com/MoviaQ/crashdb/issues/95)).

**Requirements:**
- Precompute keys/values outside timed regions and measure only engine work (issue
  #94); add a rerun/compare note.
- Use a fresh/reset database per thread-count run or normalize and document state
  (issue #94).
- Include `map_size` in LMDB settings, match sync rows with `contains("sync")`,
  detect Linux CPU model, and clean up `bench-data` on all exit paths (issue #95).
- Update tests and `docs/benchmarks` guidance; no guarantee/format change.

**Acceptance:** tests cover settings/report/cleanup; benchmark report states changed
numbers if re-measured; `scripts/check.sh` and `CI OK` are green.

## CD-054

**Test assertions, corruption checks and mutation exclusions** · 🟡 Medium · after CD-036

**Why:** failure/corruption tests accept errors or half-states as success, batch
scan and `decode_ref` lack damaged-leaf tests, helpers silently truncate scans, kill
tests do not assert the write phase, and `mutants.toml` hides all `sync_file`
mutants ([#96](https://github.com/MoviaQ/crashdb/issues/96),
[#97](https://github.com/MoviaQ/crashdb/issues/97),
[#98](https://github.com/MoviaQ/crashdb/issues/98),
[#99](https://github.com/MoviaQ/crashdb/issues/99)).

**Requirements:**
- Tighten `mark.rs` crash tests and `db.rs`/`history.rs` in-flight model with
  outcome-aware expectations (issue #96).
- Add `decode_ref` malformed tests, corrupt batch-scan leaf tests, and scan/history
  checks on damaged databases (issue #97).
- Remove or fail on scan truncation caps; assert `write_phase_kills > 0` and proper
  kill classification in kill tests (issue #98).
- Narrow/document the `sync_file` mutation exclusion; take the remaining CD-016
  notes (line-number `omit_checksum` exclusions if still present) (issue #99).
- Each tightened test must fail when the target behavior is deliberately broken.

**Acceptance:** new tests reject broken implementations; `scripts/check.sh`,
`coverage` and `mutants` pass; `CI OK` is green.

## CD-055

**Faster commit/replay encoding without extra copies** · 🟡 Medium · after CD-019

**Why:** journal encoding and `apply_committed` allocate and copy excessively:
measured 21–32 → 4–13 allocations per commit and ~35–60% CPU less in the commit
CPU path; recovery allocates 247k → 107k times on a ~3.1 MB journal
([#100](https://github.com/MoviaQ/crashdb/issues/100)).

**Requirements:**
- Add incremental/parts CRC32C and borrowed `Record::encode_into`; build journal
  bytes directly from borrowed transaction fields with exact capacity (issue #100).
- Add owned tree/store insert/delete paths used by `apply_committed` and replay,
  preserving validate-before-mutation atomicity; use `next_entry()` for history key
  collection; avoid the per-commit `HashSet` allocation and optionally the extra
  clean-journal read.
- Coordinate with CD-019/PR #77 (same commit code). Byte-for-byte journal tests,
  crash scenarios and no format/guarantee change.

**Acceptance:** before/after measurement on the same machine shows the allocation
and CPU gain; `scripts/check.sh` and `CI OK` are green.

## CD-056

**History keys without `format!`** · 🟢 Easy · after CD-019

**Why:** every history key is built with `format!` on commit and replay, costing
25–34% in the in-memory commit/recovery measurements
([#101](https://github.com/MoviaQ/crashdb/issues/101)).

**Requirements:**
- Build fixed-width decimal keys in a stack buffer/reserved `Vec` with identical
  bytes and zero padding (issue #101).
- Add tests for edge values and random values; keep ordering and format.

**Acceptance:** tests compare exact bytes; before/after measurement confirms the
gain; `scripts/check.sh` and `CI OK` are green.

## CD-057

**Faster point reads: O(1) cache eviction and allocation-free get** · 🟡 Medium · after CD-042

**Why:** cache eviction scans all 1024 frames on every miss (prototype ~25–30%
faster reads) and `Tree::get` allocates a path `Vec` plus a concatenated key on
every call ([#102](https://github.com/MoviaQ/crashdb/issues/102)).

**Requirements:**
- Replace linear victim scan with intrusive LRU list preserving pin protection,
  dirty-write-before-eviction and failed-write behavior; add pinned-head test (issue
  #102).
- Avoid per-get path allocation and full-key concatenation (reuse buffer or stack
  array; compare prefixed key directly), preserving cycle and malformed-page errors.
- Keep cache policy internal; no format/guarantee change.

**Acceptance:** cache/point-read tests pass, benchmark shows the gain without loss
elsewhere; `scripts/check.sh` and `CI OK` are green.
