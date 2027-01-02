import type {
  ByteValue,
  CrashEvent,
  Milestone,
  ParsedRecording,
} from "./types";

const EXPECTED_FORMAT = "crashdb-events";
const SUPPORTED_VERSION = 1;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function readString(
  obj: Record<string, unknown>,
  field: string,
  line: number,
): string {
  const value = obj[field];
  if (typeof value !== "string") {
    throw new Error(`Line ${line}: expected string field "${field}".`);
  }
  return value;
}

function readNonNegativeInt(
  obj: Record<string, unknown>,
  field: string,
  line: number,
): number {
  const value = obj[field];
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
    throw new Error(
      `Line ${line}: expected non-negative integer field "${field}".`,
    );
  }
  return value;
}

function readByteValue(value: unknown, field: string, line: number): ByteValue {
  if (typeof value === "string") {
    return value;
  }
  if (isRecord(value) && typeof value["hex"] === "string") {
    return { hex: value["hex"] };
  }
  throw new Error(
    `Line ${line}: expected UTF-8 string or {"hex":"..."} for "${field}".`,
  );
}

function readOptionalByteValue(
  value: unknown,
  field: string,
  line: number,
): ByteValue | null {
  if (value === null) {
    return null;
  }
  return readByteValue(value, field, line);
}

function readByteList(
  value: unknown,
  field: string,
  line: number,
): readonly ByteValue[] {
  if (!Array.isArray(value)) {
    throw new Error(`Line ${line}: expected array for "${field}".`);
  }
  return value.map((item) => readByteValue(item, field, line));
}

function readSuperblockSlot(
  obj: Record<string, unknown>,
  line: number,
): 0 | 1 {
  const slot = readNonNegativeInt(obj, "slot", line);
  if (slot !== 0 && slot !== 1) {
    throw new Error(`Line ${line}: expected superblock slot 0 or 1, got ${slot}.`);
  }
  return slot;
}

function parseEventLine(
  raw: string,
  line: number,
  expectedN: number,
): CrashEvent {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error(`Line ${line}: invalid JSON.`);
  }
  if (!isRecord(parsed)) {
    throw new Error(`Line ${line}: expected a JSON object.`);
  }

  const n = readNonNegativeInt(parsed, "n", line);
  if (n !== expectedN) {
    throw new Error(
      `Line ${line}: expected consecutive event number n=${expectedN}, got ${n}.`,
    );
  }
  const event = readString(parsed, "event", line);

  switch (event) {
    case "begin":
      return {
        n,
        event,
        tx: readNonNegativeInt(parsed, "tx", line),
        goal: readString(parsed, "goal", line),
      };
    case "change":
      return {
        n,
        event,
        tx: readNonNegativeInt(parsed, "tx", line),
        key: readByteValue(parsed["key"], "key", line),
        value: readOptionalByteValue(parsed["value"], "value", line),
      };
    case "refused":
    case "unknown":
      return {
        n,
        event,
        goal: readString(parsed, "goal", line),
        reason: readString(parsed, "reason", line),
      };
    case "confirmed":
    case "replayed":
      return {
        n,
        event,
        tx: readNonNegativeInt(parsed, "tx", line),
      };
    case "journal_write":
      return {
        n,
        event,
        file: readString(parsed, "file", line),
        offset: readNonNegativeInt(parsed, "offset", line),
        bytes: readNonNegativeInt(parsed, "bytes", line),
      };
    case "page_write": {
      const kind = readString(parsed, "kind", line);
      if (kind !== "leaf" && kind !== "internal") {
        throw new Error(`Line ${line}: unknown page kind "${kind}".`);
      }
      const base = {
        n,
        event,
        file: readString(parsed, "file", line),
        page: readNonNegativeInt(parsed, "page", line),
        kind,
      } as const;
      if (parsed["keys"] !== undefined) {
        return { ...base, keys: readByteList(parsed["keys"], "keys", line) };
      }
      if (parsed["unreadable"] !== undefined) {
        return {
          ...base,
          unreadable: readString(parsed, "unreadable", line),
        };
      }
      return base;
    }
    case "page_clear":
      return {
        n,
        event,
        file: readString(parsed, "file", line),
        page: readNonNegativeInt(parsed, "page", line),
      };
    case "superblock_write":
      return {
        n,
        event,
        file: readString(parsed, "file", line),
        slot: readSuperblockSlot(parsed, line),
        generation: readNonNegativeInt(parsed, "generation", line),
        root: readNonNegativeInt(parsed, "root", line),
      };
    case "mark_write":
      return {
        n,
        event,
        file: readString(parsed, "file", line),
        confirmed_through: readNonNegativeInt(
          parsed,
          "confirmed_through",
          line,
        ),
      };
    case "truncate":
      return {
        n,
        event,
        file: readString(parsed, "file", line),
      };
    case "sync": {
      const file = readString(parsed, "file", line);
      if (parsed["when"] !== undefined) {
        return { n, event, file, when: readString(parsed, "when", line) };
      }
      return { n, event, file };
    }
    case "page_load":
    case "page_evict":
      return {
        n,
        event,
        page: readNonNegativeInt(parsed, "page", line),
      };
    case "checkpoint_start":
    case "checkpoint_end":
    case "open":
    case "open_end":
    case "crash":
      return { n, event };
    default:
      throw new Error(`Line ${line}: unknown event "${event}".`);
  }
}

export function formatByteValue(value: ByteValue): {
  text: string;
  isHex: boolean;
} {
  if (typeof value === "string") {
    return { text: value, isHex: false };
  }
  return { text: `0x${value.hex}`, isHex: true };
}

export function isHistoryKey(key: string): boolean {
  return key.startsWith("_history/");
}

export function parseRecording(text: string): ParsedRecording {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);

  const headerLine = lines[0];
  if (headerLine === undefined) {
    throw new Error("Recording file is empty.");
  }

  let header: unknown;
  try {
    header = JSON.parse(headerLine);
  } catch {
    throw new Error("Line 1: invalid JSON header.");
  }

  if (!isRecord(header) || header["format"] !== EXPECTED_FORMAT) {
    throw new Error(
      `Line 1: expected header with "format":"${EXPECTED_FORMAT}".`,
    );
  }

  if (header["version"] !== SUPPORTED_VERSION) {
    throw new Error(
      `Line 1: unsupported event format version ${String(header["version"])} (this player supports version ${SUPPORTED_VERSION}).`,
    );
  }

  const events: CrashEvent[] = [];
  const milestones: Milestone[] = [];
  let checkpointIndex = 0;

  for (let i = 1; i < lines.length; i += 1) {
    const raw = lines[i];
    if (raw === undefined) {
      continue;
    }
    const ev = parseEventLine(raw, i + 1, i);
    events.push(ev);
    const step = events.length;

    if (ev.event === "crash") {
      milestones.push({ step, kind: "crash", label: "Power loss" });
    } else if (ev.event === "open") {
      milestones.push({ step, kind: "recovery", label: "Restart & recover" });
    } else if (ev.event === "checkpoint_start") {
      checkpointIndex += 1;
      milestones.push({
        step,
        kind: "checkpoint",
        label: `Checkpoint ${checkpointIndex}`,
      });
    } else if (ev.event === "refused") {
      milestones.push({ step, kind: "refused", label: "Refused" });
    }
  }

  return {
    version: SUPPORTED_VERSION,
    events,
    milestones,
  };
}
