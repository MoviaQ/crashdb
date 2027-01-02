export interface BundledScenario {
  readonly id: string;
  readonly title: string;
  readonly shortTitle: string;
  readonly summary: string;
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
    summary:
      "Agents load 40 products, split the B+ tree across pages, get a stale discount refused, and lose power mid-checkpoint. Every confirmed change survives.",
    source: "record_showcase seed 2027",
    file: "./recordings/tree-split-and-refusal.jsonl",
  },
  {
    id: "mid-commit-crash",
    title: "Power cut mid-commit (unfinished write vanishes)",
    shortTitle: "Mid-commit crash",
    summary:
      "12 transactions are confirmed; power cuts during transaction #13's fsync. On restart, all 12 replay from the safety log and #13 vanishes cleanly.",
    source: "examples/record seed 2",
    file: "./recordings/mid-commit-crash.jsonl",
  },
  {
    id: "checkpoint-crash",
    title: "Power cut during checkpoint (copy-on-write)",
    shortTitle: "Checkpoint crash",
    summary:
      "Power fails while updating the superblock. Copy-on-write keeps the previous tree and safety log untouched, so all 13 confirmed transactions recover.",
    source: "examples/record seed 0",
    file: "./recordings/checkpoint-crash.jsonl",
  },
  {
    id: "after-sync-crash",
    title: "Power cut after fsync, before client reply",
    shortTitle: "Crash before reply",
    summary:
      "Transaction #6 finishes fsync to disk, then power fails before the database can answer. The client sees an unknown outcome, yet #6 survives on restart.",
    source: "examples/record seed 1",
    file: "./recordings/after-sync-crash.jsonl",
  },
];
