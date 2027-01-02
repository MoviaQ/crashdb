# crashdb Crash Recovery Player

Static React + TypeScript player for [crashdb](../README.md) event journals
([decision 0003](../docs/decisions/0003-event-player-instead-of-live-visualizer.md),
[decision 0021](../docs/decisions/0021-player-in-react.md),
[decision 0022](../docs/decisions/0022-event-journal-format.md)).

## Local development

```sh
cd player
npm ci
npm run dev
```

## Checks and tests

```sh
cd player
npm run lint
npm test
npm run build
npm run test:e2e
```

## Regenerating the bundled recordings

All recordings in `public/recordings/` are real outputs from the Rust engine
running against `SimDisk`:

```sh
cargo run -q -p crashdb --example record_showcase -- player/public/recordings/tree-split-and-refusal.jsonl 2027
cargo run -q -p crashdb --example record -- 2 player/public/recordings/mid-commit-crash.jsonl
cargo run -q -p crashdb --example record -- 0 player/public/recordings/checkpoint-crash.jsonl
cargo run -q -p crashdb --example record -- 1 player/public/recordings/after-sync-crash.jsonl
```
