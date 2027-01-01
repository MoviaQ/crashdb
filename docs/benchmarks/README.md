# Benchmarks

This directory holds benchmark reports produced by `scripts/bench.sh`.

## Running

Full run (5 repetitions, 100,000 keys, 100,000 reads, 1,000 commits):

```sh
scripts/bench.sh docs/benchmarks/YYYY-MM-DD-topic.md
```

Quick smoke run (2 repetitions, 2,000 keys, 2,000 reads, 100 commits):

```sh
scripts/bench.sh --quick
```

Prefer an idle machine when recording numbers to compare commits.

## Methodology notes (after CD-053)

- Keys, values, and expected read answers are precomputed before timed regions and verified after timers stop, so headline numbers exclude harness allocations and comparisons.
- Each thread-count commit run starts from a freshly created, loaded, closed, and reopened database so later rows do not inherit a larger database state.
- LMDB runs with `map_size=1 GiB`; both LMDB rows state this explicitly in the report setup section.
- The profile breakdown filter keeps every row whose name contains `sync` (including `sync request` and `sync check`) or ends with `read`, regardless of percentage share.
- On Linux, CPU detection reads `/proc/cpuinfo`, falls back to `lscpu`, then `uname -p` (ignoring `unknown`), and finally `uname -m`.
- Temporary `target/bench-data-<pid>` directories are removed on success, error, panic, and `INT`/`TERM` signals when invoked via `scripts/bench.sh`.

## Rerunning and comparing historical reports

Reports recorded before CD-053 (`2026-12-26-cd-018.md` through `2026-12-31-cd-019.md`) were measured with key/value generation and answer checks inside the timed loops and with sequential thread-count runs sharing one open database. Do not compare raw numbers across that harness boundary directly. To compare a newer change against an older commit, re-measure both commits with the current harness on the same machine, or compare against columns produced in the same run (such as `crashdb, no grouping`).
