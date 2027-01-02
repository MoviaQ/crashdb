import { formatByteValue, isHistoryKey } from "./parser";
import type {
  CacheFrameState,
  CacheState,
  CrashEvent,
  DiskPageState,
  EnginePhase,
  MarkState,
  PageRole,
  ParsedRecording,
  PlayerSnapshot,
  PromiseSummary,
  StepNarration,
  SuperblockSlot,
  TransactionChange,
  TransactionState,
  TreeBranch,
  TreeViewState,
  WalSegment,
  WalState,
} from "./types";

interface MutablePage {
  pageId: number;
  kind: "leaf" | "internal";
  keys: string[];
  userKeys: string[];
  historyKeyCount: number;
  unreadable?: string;
  synced: boolean;
  cleared: boolean;
  writtenAtStep: number;
}

interface MutableTx {
  id: string;
  txNumber: number | null;
  goal: string;
  changes: TransactionChange[];
  status: TransactionState["status"];
  reason?: string;
  startedAtStep: number;
  confirmedAtStep: number | null;
  replayedAtStep: number | null;
  checkpointed: boolean;
}

interface MutableWalSegment {
  id: number;
  offset: number;
  bytes: number;
  txNumbers: number[];
  synced: boolean;
  rewrite: boolean;
}

interface EngineState {
  phase: EnginePhase;
  inCheckpoint: boolean;
  checkpointWrittenPages: Set<number>;
  superblocks: [SuperblockSlot | null, SuperblockSlot | null];
  syncedSuperblocks: [SuperblockSlot | null, SuperblockSlot | null];
  pages: Map<number, MutablePage>;
  syncedPages: Map<number, MutablePage>;
  cacheFrames: CacheFrameState[];
  cacheCapacity: number;
  cacheLastAction: CacheState["lastAction"];
  walSegments: MutableWalSegment[];
  walTotalBytes: number;
  walSyncedBytes: number;
  walTruncated: boolean;
  nextWalSegmentId: number;
  mark: MarkState;
  transactions: MutableTx[];
  openTxNumbers: number[];
  crashHappened: boolean;
  recoveryComplete: boolean;
  replayedSet: Set<number>;
}

function clonePage(page: MutablePage): MutablePage {
  const copy: MutablePage = {
    pageId: page.pageId,
    kind: page.kind,
    keys: [...page.keys],
    userKeys: [...page.userKeys],
    historyKeyCount: page.historyKeyCount,
    synced: page.synced,
    cleared: page.cleared,
    writtenAtStep: page.writtenAtStep,
  };
  if (page.unreadable !== undefined) {
    copy.unreadable = page.unreadable;
  }
  return copy;
}

function clonePageMap(
  source: Map<number, MutablePage>,
): Map<number, MutablePage> {
  const copy = new Map<number, MutablePage>();
  for (const [id, page] of source.entries()) {
    copy.set(id, clonePage(page));
  }
  return copy;
}

function pickActiveSuperblockSlot(
  superblocks: readonly [SuperblockSlot | null, SuperblockSlot | null],
): 0 | 1 | null {
  const s0 = superblocks[0];
  const s1 = superblocks[1];
  const v0 = s0?.synced ? s0 : null;
  const v1 = s1?.synced ? s1 : null;
  if (v0 && v1) {
    return v1.generation >= v0.generation ? 1 : 0;
  }
  if (v0) {
    return 0;
  }
  if (v1) {
    return 1;
  }
  return null;
}

function findMatchingBranchIndex(
  separators: readonly string[],
  firstKey: string,
): number {
  let chosen = 0;
  for (let i = 1; i < separators.length; i += 1) {
    const sep = separators[i];
    if (sep !== undefined && firstKey >= sep) {
      chosen = i;
    }
  }
  return chosen;
}

function computeTreeAndRoles(state: EngineState): {
  pages: DiskPageState[];
  tree: TreeViewState;
} {
  const activeSlot = pickActiveSuperblockSlot(state.superblocks);
  const activeSb = activeSlot === null ? null : state.superblocks[activeSlot];
  const rootId = activeSb?.root ?? null;
  const rootPage = rootId === null ? undefined : state.pages.get(rootId);

  const activeLeafIds = new Set<number>();
  const stagingIds = new Set<number>();
  const branches: TreeBranch[] = [];

  if (rootPage && !rootPage.cleared) {
    if (rootPage.kind === "leaf") {
      activeLeafIds.add(rootPage.pageId);
      branches.push({
        separator: "All keys",
        leafPageIds: [rootPage.pageId],
      });
    } else {
      const separators = rootPage.keys.length > 0 ? rootPage.keys : [""];
      const bucketMap: number[][] = separators.map(() => []);

      const candidateLeaves = Array.from(state.pages.values())
        .filter(
          (p) =>
            !p.cleared &&
            p.kind === "leaf" &&
            p.synced &&
            p.writtenAtStep <= rootPage.writtenAtStep,
        )
        .sort((a, b) => b.writtenAtStep - a.writtenAtStep);

      const claimedPerBucket = new Map<number, MutablePage>();
      for (const leaf of candidateLeaves) {
        const firstKey = leaf.keys[0] ?? "";
        const idx = findMatchingBranchIndex(separators, firstKey);
        if (!claimedPerBucket.has(idx)) {
          claimedPerBucket.set(idx, leaf);
        }
      }

      for (let i = 0; i < separators.length; i += 1) {
        const leaf = claimedPerBucket.get(i);
        const bucket = bucketMap[i];
        if (leaf && bucket) {
          bucket.push(leaf.pageId);
          activeLeafIds.add(leaf.pageId);
        }
      }

      for (let i = 0; i < separators.length; i += 1) {
        const sep = separators[i] ?? "";
        const nextSep = separators[i + 1];
        const label =
          i === 0
            ? nextSep !== undefined
              ? `< ${nextSep}`
              : "All keys"
            : nextSep !== undefined
              ? `${sep} .. < ${nextSep}`
              : `>= ${sep}`;
        branches.push({
          separator: label,
          leafPageIds: bucketMap[i] ?? [],
        });
      }
    }
  }

  for (const page of state.pages.values()) {
    if (page.cleared) {
      continue;
    }
    if (page.pageId === rootId || activeLeafIds.has(page.pageId)) {
      continue;
    }
    if (
      !page.synced ||
      (state.inCheckpoint && state.checkpointWrittenPages.has(page.pageId))
    ) {
      stagingIds.add(page.pageId);
    }
  }

  const pages: DiskPageState[] = Array.from(state.pages.values())
    .sort((a, b) => a.pageId - b.pageId)
    .map((page) => {
      let role: PageRole;
      if (page.cleared) {
        role = "cleared";
      } else if (page.pageId === rootId) {
        role = "root";
      } else if (stagingIds.has(page.pageId)) {
        role = "staging";
      } else if (activeLeafIds.has(page.pageId)) {
        role = "active";
      } else if (!page.synced) {
        role = "staging";
      } else {
        role = "obsolete";
      }

      const result: DiskPageState = {
        pageId: page.pageId,
        kind: page.kind,
        keys: [...page.keys],
        userKeys: [...page.userKeys],
        historyKeyCount: page.historyKeyCount,
        synced: page.synced,
        role,
        writtenAtStep: page.writtenAtStep,
      };
      if (page.unreadable !== undefined) {
        return { ...result, unreadable: page.unreadable };
      }
      return result;
    });

  const tree: TreeViewState = {
    rootPageId: rootPage && !rootPage.cleared ? rootPage.pageId : null,
    rootKind: rootPage && !rootPage.cleared ? rootPage.kind : null,
    generation: activeSb?.generation ?? null,
    branches,
    stagingPageIds: Array.from(stagingIds).sort((a, b) => a - b),
  };

  return { pages, tree };
}

function computePromise(state: EngineState): PromiseSummary {
  let confirmedCount = 0;
  let survivedCount = 0;
  let recoveredFromUnknownCount = 0;
  let vanishedUnfinishedCount = 0;
  let refusedCount = 0;

  for (const tx of state.transactions) {
    if (tx.status === "refused") {
      refusedCount += 1;
      continue;
    }
    if (tx.confirmedAtStep !== null) {
      confirmedCount += 1;
      if (state.recoveryComplete) {
        const survived =
          tx.checkpointed ||
          (tx.txNumber !== null && state.replayedSet.has(tx.txNumber));
        if (survived) {
          survivedCount += 1;
        }
      } else if (!state.crashHappened) {
        survivedCount += 1;
      }
    } else if (state.recoveryComplete) {
      if (tx.status === "replayed") {
        recoveredFromUnknownCount += 1;
      } else if (tx.status === "vanished") {
        vanishedUnfinishedCount += 1;
      }
    }
  }

  return {
    confirmedCount,
    survivedCount,
    recoveredFromUnknownCount,
    vanishedUnfinishedCount,
    refusedCount,
    crashHappened: state.crashHappened,
    recoveryComplete: state.recoveryComplete,
  };
}

function isInterruptedBeforeCompletion(
  events: readonly CrashEvent[],
  index: number,
): boolean {
  for (let next = index + 1; next < events.length; next += 1) {
    const ev = events[next];
    if (!ev) {
      return false;
    }
    if (ev.event === "page_evict") {
      continue;
    }
    return (
      ev.event === "crash" || ev.event === "unknown" || ev.event === "refused"
    );
  }
  return false;
}

function describeEvent(
  ev: CrashEvent,
  state: EngineState,
  interrupted: boolean,
): StepNarration {
  switch (ev.event) {
    case "begin":
      return {
        title: `Transaction #${ev.tx} opens`,
        plain: `An agent starts work with the goal: "${ev.goal || "(no goal)"}". Nothing is permanent yet.`,
        detail: `begin tx=${ev.tx}`,
        tone: "volatile",
      };
    case "change": {
      const key = formatByteValue(ev.key).text;
      if (ev.value === null) {
        return {
          title: `Delete ${key}`,
          plain: `Transaction #${ev.tx} stages a deletion of "${key}" in memory.`,
          detail: `change tx=${ev.tx} delete ${key}`,
          tone: "volatile",
        };
      }
      const val = formatByteValue(ev.value).text;
      const preview = val.length > 48 ? `${val.slice(0, 48)}…` : val;
      return {
        title: `Stage write to ${key}`,
        plain: `Transaction #${ev.tx} sets "${key}" to "${preview}". Still waiting to be flushed.`,
        detail: `change tx=${ev.tx} put ${key}`,
        tone: "volatile",
      };
    }
    case "refused":
      return {
        title: "Transaction refused",
        plain: `Database rejected "${ev.goal}" and wrote nothing: ${ev.reason}`,
        detail: `refused (${ev.goal})`,
        tone: "danger",
      };
    case "unknown":
      return {
        title: "Power failed mid-commit — outcome unknown",
        plain: `The disk stopped responding while saving "${ev.goal}". The client got no confirmation and must reopen to check.`,
        detail: `unknown (${ev.goal})`,
        tone: "danger",
      };
    case "confirmed":
      return {
        title: `Transaction #${ev.tx} confirmed`,
        plain: `Database replies "Committed" for transaction #${ev.tx}. From this moment, power loss cannot erase it.`,
        detail: `confirmed tx=${ev.tx}`,
        tone: "durable",
      };
    case "journal_write":
      return {
        title: `Write ${ev.bytes} B to safety log`,
        plain:
          state.phase === "recovering"
            ? `Rewriting the verified safety log (data.wal, ${ev.bytes} bytes) cleanly in place.`
            : `Appending ${ev.bytes} bytes to the safety log (data.wal at offset ${ev.offset}). Not safe until fsync finishes.`,
        detail: `journal_write ${ev.file} offset=${ev.offset} bytes=${ev.bytes}`,
        tone: state.phase === "recovering" ? "recovery" : "volatile",
      };
    case "sync": {
      const target =
        ev.file === "data.wal"
          ? "safety log (data.wal)"
          : ev.file === "data.db"
            ? "data file (data.db)"
            : "confirmation mark (data.mark)";
      if (interrupted) {
        return {
          title: `fsync on ${ev.file} interrupted`,
          plain: `The engine asked the disk to flush the ${target}, but power failed before fsync finished. Earlier synced data stays intact.`,
          detail: `sync ${ev.file} (interrupted before completion)`,
          tone: "danger",
        };
      }
      const isBg = ev.when === "background";
      return {
        title: isBg
          ? `Background fsync on ${ev.file}`
          : `Flush ${ev.file} to permanent disk`,
        plain: isBg
          ? `Asking the disk in the background to persist the ${target}.`
          : `fsync forces the ${target} onto permanent storage. Anything flushed here survives a sudden power cut.`,
        detail: isBg ? `sync ${ev.file} (background)` : `sync ${ev.file}`,
        tone: "durable",
      };
    }
    case "page_write": {
      const count = ev.keys?.length ?? 0;
      return {
        title: `Write ${ev.kind} page #${ev.page}`,
        plain:
          ev.kind === "internal"
            ? `Writing a brand-new B+ tree index page (#${ev.page}) to a free slot without touching the old tree.`
            : `Writing a 4 KB leaf page (#${ev.page}) with ${count} sorted keys to a new copy-on-write slot.`,
        detail: `page_write ${ev.file} page=${ev.page} kind=${ev.kind} keys=${count}`,
        tone: "volatile",
      };
    }
    case "page_clear":
      return {
        title: `Clear page #${ev.page}`,
        plain: `Zeroing unfinished page #${ev.page} in data.db before starting fresh.`,
        detail: `page_clear ${ev.file} page=${ev.page}`,
        tone: "neutral",
      };
    case "superblock_write":
      return {
        title: `Update superblock slot ${ev.slot} (gen ${ev.generation})`,
        plain: `Pointing superblock slot ${ev.slot} at root page #${ev.root} (generation ${ev.generation}). The older slot stays valid until fsync completes.`,
        detail: `superblock_write slot=${ev.slot} gen=${ev.generation} root=${ev.root}`,
        tone: "durable",
      };
    case "mark_write":
      return {
        title: `Save confirmation mark through tx #${ev.confirmed_through}`,
        plain: `Recording "confirmed through #${ev.confirmed_through}" in data.mark so a future restart can detect lost committed data.`,
        detail: `mark_write confirmed_through=${ev.confirmed_through}`,
        tone: "durable",
      };
    case "truncate":
      return {
        title: "Clear safety log (data.wal)",
        plain:
          "All changes are safely inside data.db and marked in data.mark, so the safety log is reset to 0 bytes.",
        detail: `truncate ${ev.file}`,
        tone: "durable",
      };
    case "page_load":
      return {
        title: `Load page #${ev.page} into RAM cache`,
        plain: `Reading 4 KB page #${ev.page} into the fast in-memory page cache. Memory is volatile and disappears on crash.`,
        detail: `page_load page=${ev.page}`,
        tone: "volatile",
      };
    case "page_evict":
      return {
        title: `Evict page #${ev.page} from RAM cache`,
        plain: `Cache is full or replacing an old page — dropping page #${ev.page} from memory to free a frame.`,
        detail: `page_evict page=${ev.page}`,
        tone: "neutral",
      };
    case "checkpoint_start":
      return {
        title: "Checkpoint started (Copy-on-Write)",
        plain:
          "Moving accumulated changes from the safety log into fresh B+ tree pages. Old pages stay untouched until the superblock flips.",
        detail: "checkpoint_start",
        tone: "neutral",
      };
    case "checkpoint_end":
      return {
        title: "Checkpoint finished",
        plain:
          "The new B+ tree version is durable, the safety log is empty, and old pages are free for reuse.",
        detail: "checkpoint_end",
        tone: "durable",
      };
    case "crash":
      return {
        title: "POWER LOST — process killed instantly",
        plain:
          "All RAM (page cache and in-memory state) vanishes immediately. Unsynced disk writes may be lost; only fsynced files survive.",
        detail: "crash",
        tone: "danger",
      };
    case "open":
      return {
        title: "Database restarts after crash",
        plain:
          "Picking the newest intact superblock, checking the confirmation mark, and scanning data.wal for surviving transactions.",
        detail: "open",
        tone: "recovery",
      };
    case "replayed":
      return {
        title: `Recovered transaction #${ev.tx}`,
        plain: `Replayed intact transaction #${ev.tx} from the safety log (data.wal) back into the live database.`,
        detail: `replayed tx=${ev.tx}`,
        tone: "recovery",
      };
    case "open_end":
      return {
        title: "Recovery complete — database ready",
        plain:
          "Every confirmed transaction survived intact. Unfinished writes disappeared cleanly with zero corruption.",
        detail: "open_end",
        tone: "durable",
      };
  }
}

function makeSnapshot(
  state: EngineState,
  step: number,
  totalSteps: number,
  event: CrashEvent | null,
  narration: StepNarration,
): PlayerSnapshot {
  const { pages, tree } = computeTreeAndRoles(state);
  const activeSuperblockSlot = pickActiveSuperblockSlot(state.superblocks);

  const wal: WalState = {
    segments: state.walSegments.map<WalSegment>((seg) => ({
      id: seg.id,
      offset: seg.offset,
      bytes: seg.bytes,
      txNumbers: [...seg.txNumbers],
      synced: seg.synced,
      rewrite: seg.rewrite,
    })),
    totalBytes: state.walTotalBytes,
    syncedBytes: state.walSyncedBytes,
    truncated: state.walTruncated,
  };

  const cache: CacheState = {
    capacity: state.cacheCapacity,
    frames: state.cacheFrames.map((f) => ({ ...f })),
    lastAction: state.cacheLastAction ? { ...state.cacheLastAction } : null,
  };

  const transactions: TransactionState[] = state.transactions.map((tx) => {
    const out: TransactionState = {
      id: tx.id,
      txNumber: tx.txNumber,
      goal: tx.goal,
      changes: tx.changes.map((c) => ({ ...c })),
      status: tx.status,
      startedAtStep: tx.startedAtStep,
      confirmedAtStep: tx.confirmedAtStep,
      replayedAtStep: tx.replayedAtStep,
      checkpointed: tx.checkpointed,
    };
    if (tx.reason !== undefined) {
      return { ...out, reason: tx.reason };
    }
    return out;
  });

  return {
    step,
    totalSteps,
    event,
    phase: state.phase,
    narration,
    superblocks: [
      state.superblocks[0] ? { ...state.superblocks[0] } : null,
      state.superblocks[1] ? { ...state.superblocks[1] } : null,
    ],
    activeSuperblockSlot,
    pages,
    tree,
    cache,
    wal,
    mark: { ...state.mark },
    transactions,
    promise: computePromise(state),
  };
}

function findTxByNumber(
  state: EngineState,
  txNumber: number,
): MutableTx | undefined {
  for (let i = state.transactions.length - 1; i >= 0; i -= 1) {
    const tx = state.transactions[i];
    if (tx && tx.txNumber === txNumber) {
      return tx;
    }
  }
  return undefined;
}

function applyEvent(
  state: EngineState,
  ev: CrashEvent,
  step: number,
  interrupted: boolean,
): void {
  state.cacheLastAction = null;

  switch (ev.event) {
    case "begin": {
      if (state.phase === "idle" || state.phase === "initializing") {
        state.phase = "running";
      }
      state.transactions.push({
        id: `tx-${ev.tx}`,
        txNumber: ev.tx,
        goal: ev.goal,
        changes: [],
        status: "open",
        startedAtStep: step,
        confirmedAtStep: null,
        replayedAtStep: null,
        checkpointed: false,
      });
      state.openTxNumbers.push(ev.tx);
      break;
    }
    case "change": {
      const tx = findTxByNumber(state, ev.tx);
      if (tx) {
        const keyFmt = formatByteValue(ev.key);
        const valFmt = ev.value === null ? null : formatByteValue(ev.value);
        tx.changes.push({
          key: keyFmt.text,
          value: valFmt === null ? null : valFmt.text,
          keyIsHex: keyFmt.isHex,
          valueIsHex: valFmt === null ? false : valFmt.isHex,
        });
      }
      break;
    }
    case "refused": {
      state.transactions.push({
        id: `refused-${ev.n}`,
        txNumber: null,
        goal: ev.goal,
        changes: [],
        status: "refused",
        reason: ev.reason,
        startedAtStep: step,
        confirmedAtStep: null,
        replayedAtStep: null,
        checkpointed: false,
      });
      break;
    }
    case "unknown": {
      const matching = [...state.transactions]
        .reverse()
        .find(
          (tx) =>
            tx.goal === ev.goal &&
            (tx.status === "open" ||
              tx.status === "in_wal" ||
              tx.status === "synced"),
        );
      if (matching) {
        matching.status = "unknown";
        matching.reason = ev.reason;
      } else {
        state.transactions.push({
          id: `unknown-${ev.n}`,
          txNumber: null,
          goal: ev.goal,
          changes: [],
          status: "unknown",
          reason: ev.reason,
          startedAtStep: step,
          confirmedAtStep: null,
          replayedAtStep: null,
          checkpointed: false,
        });
      }
      state.openTxNumbers = [];
      break;
    }
    case "confirmed": {
      const tx = findTxByNumber(state, ev.tx);
      if (tx) {
        tx.status = "confirmed";
        tx.confirmedAtStep = step;
      }
      state.openTxNumbers = state.openTxNumbers.filter((n) => n !== ev.tx);
      break;
    }
    case "journal_write": {
      const isRewrite = state.phase === "recovering" && ev.offset === 0;
      if (isRewrite) {
        state.walSegments = [];
        state.walTotalBytes = 0;
        state.walSyncedBytes = 0;
      }
      const txNumbers = isRewrite
        ? Array.from(state.replayedSet).sort((a, b) => a - b)
        : [...state.openTxNumbers];
      state.walSegments.push({
        id: state.nextWalSegmentId,
        offset: ev.offset,
        bytes: ev.bytes,
        txNumbers,
        synced: false,
        rewrite: isRewrite,
      });
      state.nextWalSegmentId += 1;
      state.walTotalBytes = Math.max(state.walTotalBytes, ev.offset + ev.bytes);
      state.walTruncated = false;
      for (const txNum of txNumbers) {
        const tx = findTxByNumber(state, txNum);
        if (tx && tx.status === "open") {
          tx.status = "in_wal";
        }
      }
      break;
    }
    case "page_write": {
      if (state.phase === "idle") {
        state.phase = "initializing";
      }
      const keys = (ev.keys ?? []).map((k) => formatByteValue(k).text);
      const userKeys = keys.filter((k) => !isHistoryKey(k));
      const historyKeyCount = keys.length - userKeys.length;
      const page: MutablePage = {
        pageId: ev.page,
        kind: ev.kind,
        keys,
        userKeys,
        historyKeyCount,
        synced: false,
        cleared: false,
        writtenAtStep: step,
      };
      if (ev.unreadable !== undefined) {
        page.unreadable = ev.unreadable;
      }
      state.pages.set(ev.page, page);
      if (state.inCheckpoint) {
        state.checkpointWrittenPages.add(ev.page);
      }
      break;
    }
    case "page_clear": {
      const existing = state.pages.get(ev.page);
      if (existing) {
        existing.cleared = true;
        existing.keys = [];
        existing.userKeys = [];
        existing.historyKeyCount = 0;
        existing.synced = false;
        existing.writtenAtStep = step;
      } else {
        state.pages.set(ev.page, {
          pageId: ev.page,
          kind: "leaf",
          keys: [],
          userKeys: [],
          historyKeyCount: 0,
          synced: false,
          cleared: true,
          writtenAtStep: step,
        });
      }
      break;
    }
    case "superblock_write": {
      if (state.phase === "idle") {
        state.phase = "initializing";
      }
      state.superblocks[ev.slot] = {
        slot: ev.slot,
        generation: ev.generation,
        root: ev.root,
        synced: false,
      };
      break;
    }
    case "mark_write": {
      state.mark = {
        confirmedThrough: ev.confirmed_through,
        synced: false,
        syncKind: null,
      };
      break;
    }
    case "truncate": {
      state.walSegments = [];
      state.walTotalBytes = 0;
      state.walSyncedBytes = 0;
      state.walTruncated = true;
      break;
    }
    case "sync": {
      if (interrupted) {
        break;
      }
      if (ev.file === "data.wal") {
        for (const seg of state.walSegments) {
          seg.synced = true;
          for (const txNum of seg.txNumbers) {
            const tx = findTxByNumber(state, txNum);
            if (tx && (tx.status === "open" || tx.status === "in_wal")) {
              tx.status = "synced";
            }
          }
        }
        state.walSyncedBytes = state.walTotalBytes;
      } else if (ev.file === "data.db") {
        for (const page of state.pages.values()) {
          page.synced = true;
        }
        for (const slot of [0, 1] as const) {
          const sb = state.superblocks[slot];
          if (sb) {
            state.superblocks[slot] = { ...sb, synced: true };
            state.syncedSuperblocks[slot] = { ...sb, synced: true };
          }
        }
        state.syncedPages = clonePageMap(state.pages);
      } else if (ev.file === "data.mark") {
        state.mark = {
          confirmedThrough: state.mark.confirmedThrough,
          synced: true,
          syncKind: ev.when === "background" ? "background" : "durable",
        };
      }
      break;
    }
    case "page_load": {
      const exists = state.cacheFrames.some((f) => f.pageId === ev.page);
      if (!exists) {
        state.cacheFrames.push({ pageId: ev.page, loadedAtStep: step });
        if (state.cacheFrames.length > state.cacheCapacity) {
          state.cacheCapacity = state.cacheFrames.length;
        }
      }
      state.cacheLastAction = { type: "load", page: ev.page };
      break;
    }
    case "page_evict": {
      state.cacheFrames = state.cacheFrames.filter((f) => f.pageId !== ev.page);
      state.cacheLastAction = { type: "evict", page: ev.page };
      break;
    }
    case "checkpoint_start": {
      state.inCheckpoint = true;
      state.checkpointWrittenPages.clear();
      state.phase = "checkpointing";
      break;
    }
    case "checkpoint_end": {
      state.inCheckpoint = false;
      state.checkpointWrittenPages.clear();
      for (const tx of state.transactions) {
        if (tx.confirmedAtStep !== null || tx.status === "replayed") {
          tx.checkpointed = true;
        }
      }
      state.phase = state.recoveryComplete ? "recovered" : "running";
      break;
    }
    case "crash": {
      state.crashHappened = true;
      state.inCheckpoint = false;
      state.checkpointWrittenPages.clear();
      state.phase = "crashed";
      state.cacheFrames = [];
      state.cacheLastAction = { type: "wiped" };
      state.pages = clonePageMap(state.syncedPages);
      state.superblocks = [
        state.syncedSuperblocks[0] ? { ...state.syncedSuperblocks[0] } : null,
        state.syncedSuperblocks[1] ? { ...state.syncedSuperblocks[1] } : null,
      ];
      state.openTxNumbers = [];
      break;
    }
    case "open": {
      state.phase = "recovering";
      state.replayedSet = new Set<number>();
      break;
    }
    case "replayed": {
      state.replayedSet.add(ev.tx);
      const tx = findTxByNumber(state, ev.tx);
      if (tx) {
        tx.status = "replayed";
        tx.replayedAtStep = step;
      }
      break;
    }
    case "open_end": {
      state.recoveryComplete = true;
      state.phase = "recovered";
      for (const tx of state.transactions) {
        if (tx.status === "refused") {
          continue;
        }
        const replayed =
          tx.txNumber !== null && state.replayedSet.has(tx.txNumber);
        if (tx.confirmedAtStep === null && !replayed) {
          tx.status = "vanished";
        }
      }
      break;
    }
  }
}

export function buildTimeline(
  recording: ParsedRecording,
): readonly PlayerSnapshot[] {
  const totalSteps = recording.events.length;
  const state: EngineState = {
    phase: "idle",
    inCheckpoint: false,
    checkpointWrittenPages: new Set(),
    superblocks: [null, null],
    syncedSuperblocks: [null, null],
    pages: new Map(),
    syncedPages: new Map(),
    cacheFrames: [],
    cacheCapacity: 4,
    cacheLastAction: null,
    walSegments: [],
    walTotalBytes: 0,
    walSyncedBytes: 0,
    walTruncated: false,
    nextWalSegmentId: 1,
    mark: { confirmedThrough: null, synced: false, syncKind: null },
    transactions: [],
    openTxNumbers: [],
    crashHappened: false,
    recoveryComplete: false,
    replayedSet: new Set(),
  };

  const snapshots: PlayerSnapshot[] = [
    makeSnapshot(state, 0, totalSteps, null, {
      title: "Ready to replay a real crash test",
      plain:
        "Press Next (or → on your keyboard) to watch crashdb write transactions, lose power mid-operation, and recover every confirmed change.",
      detail: `${totalSteps} recorded engine events (format v${recording.version})`,
      tone: "neutral",
    }),
  ];

  for (let i = 0; i < recording.events.length; i += 1) {
    const ev = recording.events[i];
    if (!ev) {
      continue;
    }
    const step = i + 1;
    const interrupted =
      ev.event === "sync" && isInterruptedBeforeCompletion(recording.events, i);
    applyEvent(state, ev, step, interrupted);
    const narration = describeEvent(ev, state, interrupted);
    snapshots.push(makeSnapshot(state, step, totalSteps, ev, narration));
  }

  return snapshots;
}
