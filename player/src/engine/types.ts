export type ByteValue = string | { readonly hex: string };

export interface BeginEvent {
  readonly n: number;
  readonly event: "begin";
  readonly tx: number;
  readonly goal: string;
}

export interface ChangeEvent {
  readonly n: number;
  readonly event: "change";
  readonly tx: number;
  readonly key: ByteValue;
  readonly value: ByteValue | null;
}

export interface RefusedEvent {
  readonly n: number;
  readonly event: "refused";
  readonly goal: string;
  readonly reason: string;
}

export interface UnknownEvent {
  readonly n: number;
  readonly event: "unknown";
  readonly goal: string;
  readonly reason: string;
}

export interface ConfirmedEvent {
  readonly n: number;
  readonly event: "confirmed";
  readonly tx: number;
}

export interface JournalWriteEvent {
  readonly n: number;
  readonly event: "journal_write";
  readonly file: string;
  readonly offset: number;
  readonly bytes: number;
}

export interface PageWriteEvent {
  readonly n: number;
  readonly event: "page_write";
  readonly file: string;
  readonly page: number;
  readonly kind: "leaf" | "internal";
  readonly keys?: readonly ByteValue[];
  readonly unreadable?: string;
}

export interface PageClearEvent {
  readonly n: number;
  readonly event: "page_clear";
  readonly file: string;
  readonly page: number;
}

export interface SuperblockWriteEvent {
  readonly n: number;
  readonly event: "superblock_write";
  readonly file: string;
  readonly slot: number;
  readonly generation: number;
  readonly root: number;
}

export interface MarkWriteEvent {
  readonly n: number;
  readonly event: "mark_write";
  readonly file: string;
  readonly confirmed_through: number;
}

export interface TruncateEvent {
  readonly n: number;
  readonly event: "truncate";
  readonly file: string;
}

export interface SyncEvent {
  readonly n: number;
  readonly event: "sync";
  readonly file: string;
  readonly when?: string;
}

export interface PageLoadEvent {
  readonly n: number;
  readonly event: "page_load";
  readonly page: number;
}

export interface PageEvictEvent {
  readonly n: number;
  readonly event: "page_evict";
  readonly page: number;
}

export interface SimpleEvent {
  readonly n: number;
  readonly event:
    | "checkpoint_start"
    | "checkpoint_end"
    | "open"
    | "open_end"
    | "crash";
}

export interface ReplayedEvent {
  readonly n: number;
  readonly event: "replayed";
  readonly tx: number;
}

export type CrashEvent =
  | BeginEvent
  | ChangeEvent
  | RefusedEvent
  | UnknownEvent
  | ConfirmedEvent
  | JournalWriteEvent
  | PageWriteEvent
  | PageClearEvent
  | SuperblockWriteEvent
  | MarkWriteEvent
  | TruncateEvent
  | SyncEvent
  | PageLoadEvent
  | PageEvictEvent
  | SimpleEvent
  | ReplayedEvent;

export interface Milestone {
  readonly step: number;
  readonly kind: "crash" | "recovery" | "checkpoint" | "refused";
  readonly label: string;
}

export interface ParsedRecording {
  readonly version: 1;
  readonly events: readonly CrashEvent[];
  readonly milestones: readonly Milestone[];
}

export type NarrationTone =
  | "neutral"
  | "durable"
  | "volatile"
  | "danger"
  | "recovery";

export interface StepNarration {
  readonly title: string;
  readonly plain: string;
  readonly detail: string;
  readonly tone: NarrationTone;
}

export interface SuperblockSlot {
  readonly slot: 0 | 1;
  readonly generation: number;
  readonly root: number;
  readonly synced: boolean;
}

export type PageRole = "root" | "active" | "staging" | "obsolete" | "cleared";

export interface DiskPageState {
  readonly pageId: number;
  readonly kind: "leaf" | "internal";
  readonly keys: readonly string[];
  readonly userKeys: readonly string[];
  readonly historyKeyCount: number;
  readonly unreadable?: string;
  readonly synced: boolean;
  readonly role: PageRole;
  readonly writtenAtStep: number;
}

export interface TreeBranch {
  readonly separator: string;
  readonly leafPageIds: readonly number[];
}

export interface TreeViewState {
  readonly rootPageId: number | null;
  readonly rootKind: "leaf" | "internal" | null;
  readonly generation: number | null;
  readonly branches: readonly TreeBranch[];
  readonly stagingPageIds: readonly number[];
}

export interface CacheFrameState {
  readonly pageId: number;
  readonly loadedAtStep: number;
}

export interface CacheState {
  readonly capacity: number;
  readonly frames: readonly CacheFrameState[];
  readonly lastAction:
    | { readonly type: "load"; readonly page: number }
    | { readonly type: "evict"; readonly page: number }
    | { readonly type: "wiped" }
    | null;
}

export interface WalSegment {
  readonly id: number;
  readonly offset: number;
  readonly bytes: number;
  readonly txNumbers: readonly number[];
  readonly synced: boolean;
  readonly rewrite: boolean;
}

export interface WalState {
  readonly segments: readonly WalSegment[];
  readonly totalBytes: number;
  readonly syncedBytes: number;
  readonly truncated: boolean;
}

export interface MarkState {
  readonly confirmedThrough: number | null;
  readonly synced: boolean;
  readonly syncKind: "durable" | "background" | null;
}

export type TransactionStatus =
  | "open"
  | "in_wal"
  | "synced"
  | "confirmed"
  | "refused"
  | "unknown"
  | "replayed"
  | "vanished";

export interface TransactionChange {
  readonly key: string;
  readonly value: string | null;
  readonly keyIsHex: boolean;
  readonly valueIsHex: boolean;
}

export interface TransactionState {
  readonly id: string;
  readonly txNumber: number | null;
  readonly goal: string;
  readonly changes: readonly TransactionChange[];
  readonly status: TransactionStatus;
  readonly reason?: string;
  readonly startedAtStep: number;
  readonly confirmedAtStep: number | null;
  readonly replayedAtStep: number | null;
  readonly checkpointed: boolean;
}

export interface PromiseSummary {
  readonly confirmedCount: number;
  readonly survivedCount: number;
  readonly recoveredFromUnknownCount: number;
  readonly vanishedUnfinishedCount: number;
  readonly refusedCount: number;
  readonly crashHappened: boolean;
  readonly recoveryComplete: boolean;
}

export type EnginePhase =
  | "idle"
  | "initializing"
  | "running"
  | "checkpointing"
  | "crashed"
  | "recovering"
  | "recovered";

export interface PlayerSnapshot {
  readonly step: number;
  readonly totalSteps: number;
  readonly event: CrashEvent | null;
  readonly phase: EnginePhase;
  readonly narration: StepNarration;
  readonly superblocks: readonly [SuperblockSlot | null, SuperblockSlot | null];
  readonly activeSuperblockSlot: 0 | 1 | null;
  readonly pages: readonly DiskPageState[];
  readonly tree: TreeViewState;
  readonly cache: CacheState;
  readonly wal: WalState;
  readonly mark: MarkState;
  readonly transactions: readonly TransactionState[];
  readonly promise: PromiseSummary;
}
