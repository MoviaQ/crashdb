import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { formatByteValue, parseRecording } from "./parser";
import { buildTimeline } from "./replay";

const RECORDINGS_DIR = resolve(import.meta.dirname, "../../public/recordings");

function loadRecording(name: string): string {
  return readFileSync(resolve(RECORDINGS_DIR, name), "utf8");
}

describe("parseRecording", () => {
  it("parses valid header and hex/utf8 byte values", () => {
    const raw = [
      '{"format":"crashdb-events","version":1}',
      '{"n":1,"event":"begin","tx":1,"goal":"test goal"}',
      '{"n":2,"event":"change","tx":1,"key":"k","value":{"hex":"ff00"}}',
      '{"n":3,"event":"change","tx":1,"key":{"hex":"dead"},"value":null}',
      '{"n":4,"event":"confirmed","tx":1}',
    ].join("\n");

    const parsed = parseRecording(raw);
    expect(parsed.version).toBe(1);
    expect(parsed.events).toHaveLength(4);
    expect(formatByteValue("hello")).toEqual({ text: "hello", isHex: false });
    expect(formatByteValue({ hex: "ff00" })).toEqual({
      text: "0xff00",
      isHex: true,
    });
  });

  it("rejects empty files, wrong format, unknown version, and malformed lines", () => {
    expect(() => parseRecording("")).toThrow(/empty/i);
    expect(() => parseRecording('{"format":"other","version":1}')).toThrow(
      /crashdb-events/i,
    );
    expect(() =>
      parseRecording('{"format":"crashdb-events","version":2}'),
    ).toThrow(/version 1/i);
    expect(() =>
      parseRecording(
        '{"format":"crashdb-events","version":1}\n{"n":1,"event":"bogus"}',
      ),
    ).toThrow(/unknown event/i);
    expect(() =>
      parseRecording('{"format":"crashdb-events","version":1}\nnot-json'),
    ).toThrow(/line 2/i);
    expect(() =>
      parseRecording(
        [
          '{"format":"crashdb-events","version":1}',
          '{"n":1,"event":"superblock_write","file":"data.db","slot":7,"generation":1,"root":2}',
        ].join("\n"),
      ),
    ).toThrow(/slot 0 or 1/i);
    expect(() =>
      parseRecording(
        [
          '{"format":"crashdb-events","version":1}',
          '{"n":1,"event":"open"}',
          '{"n":3,"event":"open_end"}',
        ].join("\n"),
      ),
    ).toThrow(/consecutive event number n=2/i);
    expect(() =>
      parseRecording(
        [
          '{"format":"crashdb-events","version":1}',
          '{"n":1,"event":"open"}',
          '{"n":1,"event":"open_end"}',
        ].join("\n"),
      ),
    ).toThrow(/consecutive event number n=2/i);
    expect(() =>
      parseRecording(
        [
          '{"format":"crashdb-events","version":1}',
          '{"n":2,"event":"open"}',
        ].join("\n"),
      ),
    ).toThrow(/consecutive event number n=1/i);
  });

  it("parses all four bundled real engine recordings without error", () => {
    for (const file of [
      "tree-split-and-refusal.jsonl",
      "mid-commit-crash.jsonl",
      "checkpoint-crash.jsonl",
      "after-sync-crash.jsonl",
    ]) {
      const parsed = parseRecording(loadRecording(file));
      expect(parsed.events.length).toBeGreaterThan(50);
      expect(parsed.milestones.some((m) => m.kind === "crash")).toBe(true);
      expect(parsed.milestones.some((m) => m.kind === "recovery")).toBe(true);
    }
  });
});

describe("buildTimeline", () => {
  it("clears volatile cache on crash and proves all 12 confirmed survive in mid-commit-crash", () => {
    const parsed = parseRecording(loadRecording("mid-commit-crash.jsonl"));
    const snapshots = buildTimeline(parsed);

    expect(snapshots).toHaveLength(parsed.events.length + 1);
    expect(snapshots[0]?.phase).toBe("idle");

    const crashMilestone = parsed.milestones.find((m) => m.kind === "crash");
    expect(crashMilestone).toBeDefined();
    const atCrash = snapshots[crashMilestone!.step]!;
    expect(atCrash.phase).toBe("crashed");
    expect(atCrash.cache.frames).toHaveLength(0);
    expect(atCrash.cache.lastAction).toEqual({ type: "wiped" });

    const final = snapshots[snapshots.length - 1]!;
    expect(final.promise.crashHappened).toBe(true);
    expect(final.promise.recoveryComplete).toBe(true);
    expect(final.promise.confirmedCount).toBe(12);
    expect(final.promise.survivedCount).toBe(12);
    expect(final.promise.vanishedUnfinishedCount).toBe(1);

    const tx13 = final.transactions.find((t) => t.txNumber === 13);
    expect(tx13?.status).toBe("vanished");
  });

  it("tracks multi-page B+ tree split, cache evictions, and refused condition in showcase", () => {
    const parsed = parseRecording(
      loadRecording("tree-split-and-refusal.jsonl"),
    );
    const snapshots = buildTimeline(parsed);
    const final = snapshots[snapshots.length - 1]!;

    expect(final.tree.rootKind).toBe("internal");
    expect(final.tree.branches.length).toBeGreaterThanOrEqual(3);
    expect(final.promise.refusedCount).toBe(2);
    expect(final.promise.confirmedCount).toBe(7);
    expect(final.promise.survivedCount).toBe(7);
    expect(final.promise.recoveryComplete).toBe(true);

    const sawEviction = snapshots.some(
      (s) => s.cache.lastAction?.type === "evict",
    );
    expect(sawEviction).toBe(true);

    const afterPageSyncBeforeFlip = snapshots[161]!;
    expect(afterPageSyncBeforeFlip.tree.rootPageId).toBe(5);
    expect(afterPageSyncBeforeFlip.tree.stagingPageIds).toEqual([3, 6, 7, 8]);
    for (const id of [3, 6, 7, 8]) {
      expect(
        afterPageSyncBeforeFlip.pages.find((p) => p.pageId === id)?.role,
      ).toBe("staging");
    }

    const afterSuperblockFlip = snapshots[163]!;
    expect(afterSuperblockFlip.tree.rootPageId).toBe(8);
    expect(afterSuperblockFlip.tree.stagingPageIds).toEqual([]);
    expect(
      afterSuperblockFlip.pages.find((p) => p.pageId === 8)?.role,
    ).toBe("root");
    for (const id of [3, 6, 7]) {
      expect(
        afterSuperblockFlip.pages.find((p) => p.pageId === id)?.role,
      ).toBe("active");
    }
    for (const id of [2, 4, 5]) {
      expect(
        afterSuperblockFlip.pages.find((p) => p.pageId === id)?.role,
      ).toBe("obsolete");
    }
  });

  it("tracks unknown-outcome transaction surviving after fsync in after-sync-crash", () => {
    const parsed = parseRecording(loadRecording("after-sync-crash.jsonl"));
    const snapshots = buildTimeline(parsed);
    const final = snapshots[snapshots.length - 1]!;

    expect(final.promise.confirmedCount).toBe(5);
    expect(final.promise.survivedCount).toBe(5);
    expect(final.promise.recoveredFromUnknownCount).toBe(1);
    expect(final.promise.vanishedUnfinishedCount).toBe(0);
    const tx6 = final.transactions.find((t) => t.txNumber === 6);
    expect(tx6?.status).toBe("replayed");
  });

  it("handles copy-on-write checkpoint crash cleanly in checkpoint-crash", () => {
    const parsed = parseRecording(loadRecording("checkpoint-crash.jsonl"));
    const snapshots = buildTimeline(parsed);

    const afterPageSync = snapshots[104]!;
    expect(afterPageSync.tree.rootPageId).toBe(2);
    expect(afterPageSync.tree.stagingPageIds).toEqual([3]);
    expect(afterPageSync.pages.find((p) => p.pageId === 3)?.role).toBe(
      "staging",
    );

    const crashMilestone = parsed.milestones.find((m) => m.kind === "crash");
    expect(crashMilestone).toBeDefined();
    const atCrash = snapshots[crashMilestone!.step]!;
    expect(atCrash.tree.generation).toBe(2);
    expect(atCrash.tree.rootPageId).toBe(2);

    const final = snapshots[snapshots.length - 1]!;
    expect(final.promise.confirmedCount).toBe(13);
    expect(final.promise.survivedCount).toBe(13);
    expect(final.promise.recoveryComplete).toBe(true);
    expect(final.wal.truncated).toBe(true);
    expect(final.wal.totalBytes).toBe(0);
    expect(final.tree.generation).toBe(3);
    expect(final.tree.rootPageId).toBe(3);
  });

  it("handles page_clear, unreadable pages, and hex byte values cleanly", () => {
    const raw = [
      '{"format":"crashdb-events","version":1}',
      '{"n":1,"event":"page_clear","file":"data.db","page":1}',
      '{"n":2,"event":"page_write","file":"data.db","page":2,"kind":"leaf","unreadable":"corrupt payload"}',
      '{"n":3,"event":"sync","file":"data.db"}',
      '{"n":4,"event":"begin","tx":1,"goal":"binary write"}',
      '{"n":5,"event":"change","tx":1,"key":{"hex":"cafe"},"value":{"hex":"beef"}}',
      '{"n":6,"event":"confirmed","tx":1}',
    ].join("\n");

    const parsed = parseRecording(raw);
    const snapshots = buildTimeline(parsed);
    const final = snapshots[snapshots.length - 1]!;

    const clearedPage = final.pages.find((p) => p.pageId === 1);
    expect(clearedPage?.role).toBe("cleared");

    const badPage = final.pages.find((p) => p.pageId === 2);
    expect(badPage?.unreadable).toBe("corrupt payload");

    const tx1 = final.transactions.find((t) => t.txNumber === 1);
    expect(tx1?.changes[0]).toEqual({
      key: "0xcafe",
      value: "0xbeef",
      keyIsHex: true,
      valueIsHex: true,
    });
  });
});
