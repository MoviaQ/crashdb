import type { PlayerSnapshot } from "../engine/types";
import { BoltIcon, ShieldCheckIcon } from "./Icons";

interface StoryBannerProps {
  readonly snapshot: PlayerSnapshot;
  readonly isPlaying: boolean;
}

const PHASE_LABELS: Record<PlayerSnapshot["phase"], string> = {
  idle: "Ready",
  initializing: "Creating database",
  running: "Normal operation",
  checkpointing: "Checkpoint (Copy-on-Write)",
  crashed: "POWER LOST",
  recovering: "Recovering after crash",
  recovered: "Recovered & intact",
};

export function StoryBanner({ snapshot, isPlaying }: StoryBannerProps) {
  const { narration, promise, phase } = snapshot;

  const verdictText = (() => {
    if (promise.recoveryComplete) {
      const parts = [
        `${promise.survivedCount}/${promise.confirmedCount} confirmed survived`,
      ];
      if (promise.recoveredFromUnknownCount > 0) {
        parts.push(
          `${promise.recoveredFromUnknownCount} synced-before-reply recovered`,
        );
      }
      if (promise.vanishedUnfinishedCount > 0) {
        parts.push(
          `${promise.vanishedUnfinishedCount} unfinished cleanly vanished`,
        );
      }
      if (promise.refusedCount > 0) {
        parts.push(`${promise.refusedCount} refused safely`);
      }
      return parts.join(" · ");
    }
    if (promise.crashHappened) {
      return `Power cut with ${promise.confirmedCount} confirmed transactions on disk — watch recovery next`;
    }
    return `${promise.confirmedCount} confirmed so far${promise.refusedCount > 0 ? ` · ${promise.refusedCount} refused` : ""}`;
  })();

  return (
    <section
      className={`story-banner tone-${narration.tone}`}
      aria-label="Current step explanation"
    >
      <div className="story-main" aria-live={isPlaying ? "off" : "polite"}>
        <div className="story-top">
          <span className={`phase-badge phase-${phase}`}>
            {phase === "crashed" && <BoltIcon width={13} height={13} />}
            {phase === "recovered" && <ShieldCheckIcon width={13} height={13} />}
            {PHASE_LABELS[phase]}
          </span>
          <span className="event-tag mono">{narration.detail}</span>
        </div>

        <h2 className="story-title" data-testid="step-title">
          {narration.title}
        </h2>
        <p className="story-plain">{narration.plain}</p>
      </div>

      <div
        className={
          promise.recoveryComplete
            ? "promise-verdict is-verified"
            : "promise-verdict"
        }
        data-testid="promise-verdict"
      >
        <div className="verdict-head">
          <ShieldCheckIcon width={16} height={16} />
          <span className="verdict-label">
            {promise.recoveryComplete ? "Promise verified" : "Durability tracker"}
          </span>
        </div>
        <p className="verdict-text">{verdictText}</p>
      </div>
    </section>
  );
}
