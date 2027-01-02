import type { PlayerSnapshot } from "../engine/types";
import { BoltIcon, CpuIcon, JournalIcon } from "./Icons";

interface MemoryAndLogPanelProps {
  readonly snapshot: PlayerSnapshot;
}

export function MemoryAndLogPanel({ snapshot }: MemoryAndLogPanelProps) {
  const { cache, wal, mark, phase } = snapshot;

  const slots = Array.from({ length: cache.capacity }, (_, idx) => {
    return cache.frames[idx] ?? null;
  });

  const syncedPercent =
    wal.totalBytes > 0
      ? Math.min(100, Math.round((wal.syncedBytes / wal.totalBytes) * 100))
      : 0;

  return (
    <div className="side-stack">
      <section
        className={`panel panel-ram ${phase === "crashed" ? "is-wiped" : ""}`}
        aria-labelledby="cache-heading"
      >
        <div className="panel-header">
          <div className="panel-title-wrap">
            <CpuIcon width={18} height={18} />
            <h2 id="cache-heading">Page Cache</h2>
            <span className="file-chip mono">RAM</span>
          </div>
          <span className="durability-tag is-volatile">Lost on power cut</span>
        </div>

        {cache.lastAction?.type === "wiped" ? (
          <div className="ram-wiped-banner" data-testid="cache-wiped">
            <BoltIcon width={16} height={16} />
            <span>
              Power cut wiped RAM immediately — all {cache.capacity} frames are
              now empty.
            </span>
          </div>
        ) : (
          <div className="cache-status-line">
            <span className="mono">
              {cache.frames.length} / {cache.capacity} frames used
            </span>
            {cache.lastAction?.type === "load" && (
              <span className="mini-badge is-volatile">
                Loaded page #{cache.lastAction.page}
              </span>
            )}
            {cache.lastAction?.type === "evict" && (
              <span className="mini-badge is-neutral">
                Evicted page #{cache.lastAction.page}
              </span>
            )}
          </div>
        )}

        <div className="cache-grid" data-testid="cache-frames">
          {slots.map((frame, index) => {
            const isRecentLoad =
              frame !== null &&
              cache.lastAction?.type === "load" &&
              cache.lastAction.page === frame.pageId;
            return (
              <div
                key={index}
                className={`cache-slot ${frame ? "is-filled" : "is-empty"} ${isRecentLoad ? "is-fresh" : ""}`}
              >
                <span className="slot-idx mono">Slot {index}</span>
                {frame ? (
                  <strong className="mono">Page #{frame.pageId}</strong>
                ) : (
                  <span className="slot-empty-text">Empty</span>
                )}
              </div>
            );
          })}
        </div>
      </section>

      <section className="panel panel-wal" aria-labelledby="wal-heading">
        <div className="panel-header">
          <div className="panel-title-wrap">
            <JournalIcon width={18} height={18} />
            <h2 id="wal-heading">Safety Log &amp; Mark</h2>
            <span className="file-chip mono">data.wal</span>
          </div>
          <span className="durability-tag is-durable">Replayed on restart</span>
        </div>

        <div className="wal-meter">
          <div className="wal-meter-head mono">
            <span>
              Synced: {wal.syncedBytes.toLocaleString("en-US")} /{" "}
              {wal.totalBytes.toLocaleString("en-US")} B
            </span>
            <span>
              {wal.truncated
                ? "Truncated (clean)"
                : wal.totalBytes === 0
                  ? "Empty"
                  : `${syncedPercent}% durable`}
            </span>
          </div>
          <div className="meter-track" aria-hidden="true">
            <div
              className="meter-fill"
              style={{ width: `${syncedPercent}%` }}
            />
          </div>
        </div>

        {wal.segments.length === 0 ? (
          <p className="empty-hint">
            {wal.truncated
              ? "Safety log was truncated to 0 bytes after checkpoint secured all data."
              : "No journal writes yet."}
          </p>
        ) : (
          <ul className="wal-list" role="list">
            {wal.segments.slice(-8).map((seg) => (
              <li
                key={seg.id}
                className={`wal-item ${seg.synced ? "is-synced" : "is-unsynced"}`}
              >
                <div className="wal-item-left">
                  <span className="mono wal-offset">@{seg.offset}</span>
                  <span className="mono wal-bytes">+{seg.bytes} B</span>
                  {seg.txNumbers.length > 0 && (
                    <span className="wal-txs mono">
                      {seg.rewrite ? "rewrite " : ""}
                      tx{" "}
                      {seg.txNumbers.length <= 3
                        ? seg.txNumbers.map((n) => `#${n}`).join(", ")
                        : `#${seg.txNumbers[0]}..#${seg.txNumbers[seg.txNumbers.length - 1]}`}
                    </span>
                  )}
                </div>
                <span
                  className={
                    seg.synced
                      ? "mini-badge is-durable"
                      : phase === "crashed"
                        ? "mini-badge is-danger"
                        : "mini-badge is-volatile"
                  }
                >
                  {seg.synced
                    ? "fsynced"
                    : phase === "crashed"
                      ? "unsynced at crash"
                      : "buffered"}
                </span>
              </li>
            ))}
          </ul>
        )}

        <div className="mark-row">
          <div>
            <span className="mark-title">Confirmation mark</span>{" "}
            <span className="file-chip mono">data.mark</span>
          </div>
          <div className="mark-value mono">
            {mark.confirmedThrough === null ? (
              <span className="slot-empty-text">Not initialized</span>
            ) : (
              <>
                <span>through tx #{mark.confirmedThrough}</span>
                <span
                  className={
                    mark.synced
                      ? "mini-badge is-durable"
                      : "mini-badge is-volatile"
                  }
                >
                  {mark.synced
                    ? mark.syncKind === "background"
                      ? "bg sync"
                      : "synced"
                    : "pending"}
                </span>
              </>
            )}
          </div>
        </div>
      </section>
    </div>
  );
}
