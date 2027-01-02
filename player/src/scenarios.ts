export interface BundledScenario {
  readonly id: string;
  readonly title: string;
  readonly shortTitle: string;
  readonly tag: string;
  readonly summary: string;
  readonly outcome: string;
  readonly source: string;
  readonly file: string;
}

export const BUNDLED_SCENARIOS: readonly [
  BundledScenario,
  ...BundledScenario[],
] = [
  {
    id: "tree-split-and-refusal",
    title: "Catalog split, refused retry & checkpoint crash",
    shortTitle: "Full tour",
    tag: "169 events · B+ tree split",
    summary:
      "Agents stock 40 products, split the B+ tree across multiple 4 KB leaves, have a stale discount safely refused, and lose power mid-checkpoint.",
    outcome: "7/7 confirmed survive · 2 refused safely",
    source: "record_showcase seed 2027",
    file: "./recordings/tree-split-and-refusal.jsonl",
  },
  {
    id: "mid-commit-crash",
    title: "Power cut mid-commit",
    shortTitle: "Mid-commit crash",
    tag: "131 events · unfinished write",
    summary:
      "Twelve transactions are confirmed on disk; power cuts in the middle of transaction #13's fsync.",
    outcome: "12/12 confirmed survive · #13 vanishes cleanly",
    source: "examples/record seed 2",
    file: "./recordings/mid-commit-crash.jsonl",
  },
  {
    id: "checkpoint-crash",
    title: "Power cut during checkpoint",
    shortTitle: "Checkpoint crash",
    tag: "143 events · copy-on-write",
    summary:
      "Power fails while writing the new superblock. Copy-on-write leaves the previous tree and safety log untouched.",
    outcome: "13/13 confirmed recover from old tree + WAL",
    source: "examples/record seed 0",
    file: "./recordings/checkpoint-crash.jsonl",
  },
  {
    id: "after-sync-crash",
    title: "Power cut after fsync, before reply",
    shortTitle: "Crash before reply",
    tag: "78 events · unknown outcome",
    summary:
      "Transaction #6 finishes fsync to disk, then power fails before the database can answer the client.",
    outcome: "5/5 confirmed + #6 recovered intact on restart",
    source: "examples/record seed 1",
    file: "./recordings/after-sync-crash.jsonl",
  },
];
