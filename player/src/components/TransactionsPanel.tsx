import type { PlayerSnapshot, TransactionState } from "../engine/types";
import { CheckCircleIcon, RefreshIcon, XCircleIcon } from "./Icons";

interface TransactionsPanelProps {
  readonly snapshot: PlayerSnapshot;
}

const STATUS_META: Record<
  TransactionState["status"],
  { readonly label: string; readonly className: string }
> = {
  open: { label: "Staged in RAM", className: "tx-status-volatile" },
  in_wal: { label: "Buffered in log", className: "tx-status-volatile" },
  synced: { label: "fsynced to disk", className: "tx-status-durable" },
  confirmed: { label: "Confirmed", className: "tx-status-durable" },
  refused: { label: "Refused", className: "tx-status-danger" },
  unknown: { label: "Unknown (power cut)", className: "tx-status-danger" },
  replayed: { label: "Recovered", className: "tx-status-recovery" },
  vanished: { label: "Vanished on crash", className: "tx-status-neutral" },
};

export function TransactionsPanel({ snapshot }: TransactionsPanelProps) {
  const { transactions, event } = snapshot;

  const activeTxNumber =
    event && "tx" in event ? event.tx : null;

  return (
    <section className="panel panel-tx" aria-labelledby="tx-heading">
      <div className="panel-header">
        <div className="panel-title-wrap">
          <h2 id="tx-heading">Transactions &amp; Agent Goals</h2>
          <span className="count-pill mono">{transactions.length}</span>
        </div>
        <span className="sub-hint">
          Every agent write declares a human-readable goal
        </span>
      </div>

      {transactions.length === 0 ? (
        <p className="empty-hint">
          No transactions submitted yet. Press Next to watch agents send
          goal-tagged changes.
        </p>
      ) : (
        <ol className="tx-list" role="list">
          {[...transactions].reverse().map((tx) => {
            const meta = STATUS_META[tx.status];
            const isActive =
              (activeTxNumber !== null && tx.txNumber === activeTxNumber) ||
              (tx.txNumber === null && tx.startedAtStep === snapshot.step);
            return (
              <li
                key={tx.id}
                className={`tx-item ${isActive ? "is-highlighted" : ""} tx-row-${tx.status}`}
              >
                <div className="tx-top">
                  <div className="tx-title-group">
                    <span className="tx-num mono">
                      {tx.txNumber !== null ? `tx #${tx.txNumber}` : "attempt"}
                    </span>
                    <strong className="tx-goal">
                      {tx.goal || "(empty goal)"}
                    </strong>
                  </div>

                  <span className={`tx-badge ${meta.className}`}>
                    {(tx.status === "confirmed" || tx.status === "synced") && (
                      <CheckCircleIcon width={13} height={13} />
                    )}
                    {tx.status === "replayed" && (
                      <RefreshIcon width={13} height={13} />
                    )}
                    {(tx.status === "refused" || tx.status === "unknown") && (
                      <XCircleIcon width={13} height={13} />
                    )}
                    <span>{meta.label}</span>
                  </span>
                </div>

                {tx.changes.length > 0 && (
                  <div className="tx-changes mono">
                    {tx.changes.slice(0, 4).map((change, idx) => (
                      <span
                        key={`${change.key}-${idx}`}
                        className={
                          change.value === null
                            ? "change-chip is-delete"
                            : "change-chip is-put"
                        }
                      >
                        {change.value === null
                          ? `del ${change.key}`
                          : `put ${change.key}`}
                      </span>
                    ))}
                    {tx.changes.length > 4 && (
                      <span className="change-chip is-more">
                        +{tx.changes.length - 4} more keys
                      </span>
                    )}
                  </div>
                )}

                {tx.reason && <p className="tx-reason">{tx.reason}</p>}
              </li>
            );
          })}
        </ol>
      )}
    </section>
  );
}
