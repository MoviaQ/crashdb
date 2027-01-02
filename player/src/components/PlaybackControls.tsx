import type { Milestone } from "../engine/types";
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  BoltIcon,
  PauseIcon,
  PlayIcon,
  RefreshIcon,
  SkipBackIcon,
  SkipForwardIcon,
} from "./Icons";

interface PlaybackControlsProps {
  readonly step: number;
  readonly totalSteps: number;
  readonly isPlaying: boolean;
  readonly speed: number;
  readonly milestones: readonly Milestone[];
  readonly onStepChange: (step: number) => void;
  readonly onBack: () => void;
  readonly onNext: () => void;
  readonly onTogglePlay: () => void;
  readonly onSpeedChange: (speed: number) => void;
}

const SPEED_OPTIONS = [0.5, 1, 2, 4] as const;

export function PlaybackControls({
  step,
  totalSteps,
  isPlaying,
  speed,
  milestones,
  onStepChange,
  onBack,
  onNext,
  onTogglePlay,
  onSpeedChange,
}: PlaybackControlsProps) {
  const firstCrash = milestones.find((m) => m.kind === "crash");
  const firstRecovery = milestones.find((m) => m.kind === "recovery");
  const firstRefused = milestones.find((m) => m.kind === "refused");
  const firstCheckpoint = milestones.find((m) => m.kind === "checkpoint");

  return (
    <section className="playback-bar" aria-label="Playback controls">
      <div className="playback-row">
        <div className="transport-group">
          <button
            type="button"
            className="btn btn-icon"
            onClick={() => onStepChange(0)}
            disabled={step <= 0}
            aria-label="Go to first step"
          >
            <SkipBackIcon />
          </button>

          <button
            type="button"
            className="btn btn-secondary"
            onClick={onBack}
            disabled={step <= 0}
          >
            <ArrowLeftIcon />
            <span>Back</span>
          </button>

          <button
            type="button"
            className="btn btn-primary"
            onClick={onTogglePlay}
          >
            {isPlaying ? <PauseIcon /> : <PlayIcon />}
            <span>{isPlaying ? "Pause" : step >= totalSteps ? "Replay" : "Play"}</span>
          </button>

          <button
            type="button"
            className="btn btn-secondary"
            onClick={onNext}
            disabled={step >= totalSteps}
          >
            <span>Next</span>
            <ArrowRightIcon />
          </button>

          <button
            type="button"
            className="btn btn-icon"
            onClick={() => onStepChange(totalSteps)}
            disabled={step >= totalSteps}
            aria-label="Go to last step"
          >
            <SkipForwardIcon />
          </button>
        </div>

        <div className="playback-meta">
          <span className="step-counter mono" data-testid="step-counter">
            Step {step} / {totalSteps}
          </span>

          <div className="speed-group" role="group" aria-label="Playback speed">
            {SPEED_OPTIONS.map((option) => (
              <button
                key={option}
                type="button"
                className={
                  speed === option ? "speed-pill is-active" : "speed-pill"
                }
                aria-pressed={speed === option}
                onClick={() => onSpeedChange(option)}
              >
                {option}×
              </button>
            ))}
          </div>
        </div>
      </div>

      <div className="scrubber-wrap">
        <label htmlFor="timeline-scrubber" className="visually-hidden">
          Scrub through recording steps
        </label>
        <input
          id="timeline-scrubber"
          type="range"
          min={0}
          max={totalSteps}
          value={step}
          onChange={(e) => onStepChange(Number(e.target.value))}
          className="timeline-range"
        />
        {totalSteps > 0 && (
          <div className="scrubber-ticks" aria-hidden="true">
            {milestones.map((m) => {
              const pct = (m.step / totalSteps) * 100;
              return (
                <span
                  key={`${m.kind}-${m.step}`}
                  className={`tick tick-${m.kind}`}
                  style={{ left: `${pct}%` }}
                />
              );
            })}
          </div>
        )}
      </div>

      <div className="jump-row">
        <div className="jump-buttons" role="group" aria-label="Jump to key moments">
          {firstCheckpoint && (
            <button
              type="button"
              className="jump-chip"
              onClick={() => onStepChange(firstCheckpoint.step)}
            >
              <span>Checkpoint</span>
              <span className="mono">#{firstCheckpoint.step}</span>
            </button>
          )}
          {firstRefused && (
            <button
              type="button"
              className="jump-chip jump-warn"
              onClick={() => onStepChange(firstRefused.step)}
            >
              <span>Refused write</span>
              <span className="mono">#{firstRefused.step}</span>
            </button>
          )}
          {firstCrash && (
            <button
              type="button"
              className="jump-chip jump-crash"
              onClick={() => onStepChange(firstCrash.step)}
            >
              <BoltIcon width={13} height={13} />
              <span>Power loss</span>
              <span className="mono">#{firstCrash.step}</span>
            </button>
          )}
          {firstRecovery && (
            <button
              type="button"
              className="jump-chip jump-recovery"
              onClick={() => onStepChange(firstRecovery.step)}
            >
              <RefreshIcon width={13} height={13} />
              <span>Recovery</span>
              <span className="mono">#{firstRecovery.step}</span>
            </button>
          )}
        </div>

        <p className="keyboard-hints">
          Keys: <kbd>←</kbd> <kbd>→</kbd> step · <kbd>Space</kbd> play ·{" "}
          <kbd>C</kbd> crash · <kbd>R</kbd> recovery · <kbd>Home</kbd>/<kbd>End</kbd>
        </p>
      </div>
    </section>
  );
}
