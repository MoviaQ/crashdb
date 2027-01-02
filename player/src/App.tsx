import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { DragEvent } from "react";
import { HeaderBar } from "./components/HeaderBar";
import { MemoryAndLogPanel } from "./components/MemoryAndLogPanel";
import { PlaybackControls } from "./components/PlaybackControls";
import { StoryBanner } from "./components/StoryBanner";
import { TransactionsPanel } from "./components/TransactionsPanel";
import { TreeAndPagesPanel } from "./components/TreeAndPagesPanel";
import { parseRecording } from "./engine/parser";
import { buildTimeline } from "./engine/replay";
import type { ParsedRecording, PlayerSnapshot } from "./engine/types";
import { BUNDLED_SCENARIOS } from "./scenarios";

interface LoadedData {
  readonly recording: ParsedRecording;
  readonly snapshots: readonly PlayerSnapshot[];
  readonly summary: string;
  readonly source: string;
  readonly customFileName: string | null;
}

const DEFAULT_SCENARIO = BUNDLED_SCENARIOS[0];

export function App() {
  const [activeScenarioId, setActiveScenarioId] = useState<string>(
    DEFAULT_SCENARIO.id,
  );
  const [loaded, setLoaded] = useState<LoadedData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [step, setStep] = useState(0);
  const [isPlaying, setIsPlaying] = useState(false);
  const [speed, setSpeed] = useState(1);
  const [isDragging, setIsDragging] = useState(false);
  const loadSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  const loadBundledScenario = useCallback(async (id: string) => {
    const scenario =
      BUNDLED_SCENARIOS.find((s) => s.id === id) ?? DEFAULT_SCENARIO;
    loadSeqRef.current += 1;
    const seq = loadSeqRef.current;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    setActiveScenarioId(scenario.id);
    setIsPlaying(false);
    setError(null);

    try {
      const response = await fetch(scenario.file, { signal: controller.signal });
      if (!response.ok) {
        throw new Error(
          `Could not fetch ${scenario.file} (HTTP ${response.status}).`,
        );
      }
      const text = await response.text();
      if (loadSeqRef.current !== seq) {
        return;
      }
      const recording = parseRecording(text);
      const snapshots = buildTimeline(recording);
      setLoaded({
        recording,
        snapshots,
        summary: scenario.summary,
        source: scenario.source,
        customFileName: null,
      });
      setStep(0);
      document.title = `${scenario.shortTitle} | crashdb Crash Player`;
    } catch (err) {
      if (controller.signal.aborted || loadSeqRef.current !== seq) {
        return;
      }
      setError(
        err instanceof Error ? err.message : "Failed to load recording.",
      );
    }
  }, []);

  useEffect(() => {
    void loadBundledScenario(DEFAULT_SCENARIO.id);
    return () => {
      abortRef.current?.abort();
    };
  }, [loadBundledScenario]);

  const handleUploadFile = useCallback((file: File) => {
    loadSeqRef.current += 1;
    const seq = loadSeqRef.current;
    abortRef.current?.abort();
    abortRef.current = null;
    setIsPlaying(false);
    setError(null);
    file
      .text()
      .then((text) => {
        if (loadSeqRef.current !== seq) {
          return;
        }
        const recording = parseRecording(text);
        const snapshots = buildTimeline(recording);
        setLoaded({
          recording,
          snapshots,
          summary: `Loaded ${recording.events.length} recorded engine events from "${file.name}".`,
          source: `custom file (${recording.events.length} events)`,
          customFileName: file.name,
        });
        setStep(0);
        document.title = `${file.name} | crashdb Crash Player`;
      })
      .catch((err) => {
        if (loadSeqRef.current !== seq) {
          return;
        }
        setError(
          err instanceof Error
            ? `Could not parse "${file.name}": ${err.message}`
            : `Could not read "${file.name}".`,
        );
      });
  }, []);

  const totalSteps = loaded ? loaded.recording.events.length : 0;

  const goToStep = useCallback(
    (next: number) => {
      const clamped = Math.max(0, Math.min(totalSteps, next));
      setStep(clamped);
      if (clamped >= totalSteps) {
        setIsPlaying(false);
      }
    },
    [totalSteps],
  );

  const handleBack = useCallback(() => {
    setIsPlaying(false);
    setStep((prev) => Math.max(0, prev - 1));
  }, []);

  const handleNext = useCallback(() => {
    setIsPlaying(false);
    setStep((prev) => Math.min(totalSteps, prev + 1));
  }, [totalSteps]);

  const handleTogglePlay = useCallback(() => {
    setIsPlaying((prev) => {
      if (!prev && step >= totalSteps) {
        setStep(0);
      }
      return !prev;
    });
  }, [step, totalSteps]);

  useEffect(() => {
    if (!isPlaying || totalSteps === 0) {
      return;
    }
    const intervalMs = Math.max(120, Math.round(700 / speed));
    const timer = window.setInterval(() => {
      setStep((prev) => {
        if (prev >= totalSteps) {
          setIsPlaying(false);
          return prev;
        }
        const next = prev + 1;
        if (next >= totalSteps) {
          setIsPlaying(false);
        }
        return next;
      });
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [isPlaying, speed, totalSteps]);

  const milestones = useMemo(
    () => loaded?.recording.milestones ?? [],
    [loaded],
  );

  const keyActionsRef = useRef({
    goToStep,
    handleBack,
    handleNext,
    handleTogglePlay,
    milestones,
    totalSteps,
  });
  keyActionsRef.current = {
    goToStep,
    handleBack,
    handleNext,
    handleTogglePlay,
    milestones,
    totalSteps,
  };

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target;
      if (target instanceof HTMLInputElement && target.type === "range") {
        if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
          return;
        }
      } else if (
        target instanceof HTMLElement &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      if (event.metaKey || event.ctrlKey || event.altKey) {
        return;
      }

      const actions = keyActionsRef.current;

      switch (event.key) {
        case "ArrowRight":
        case "n":
        case "j":
          event.preventDefault();
          actions.handleNext();
          break;
        case "ArrowLeft":
        case "p":
        case "k":
          event.preventDefault();
          actions.handleBack();
          break;
        case " ":
          if (
            target instanceof HTMLButtonElement ||
            target instanceof HTMLAnchorElement
          ) {
            return;
          }
          event.preventDefault();
          actions.handleTogglePlay();
          break;
        case "Home":
          event.preventDefault();
          setIsPlaying(false);
          actions.goToStep(0);
          break;
        case "End":
          event.preventDefault();
          setIsPlaying(false);
          actions.goToStep(actions.totalSteps);
          break;
        case "c":
        case "C": {
          const crash = actions.milestones.find((m) => m.kind === "crash");
          if (crash) {
            event.preventDefault();
            setIsPlaying(false);
            actions.goToStep(crash.step);
          }
          break;
        }
        case "r":
        case "R": {
          const recovery = actions.milestones.find(
            (m) => m.kind === "recovery",
          );
          if (recovery) {
            event.preventDefault();
            setIsPlaying(false);
            actions.goToStep(recovery.step);
          }
          break;
        }
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const handleDragOver = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setIsDragging(true);
  };

  const handleDragLeave = () => {
    setIsDragging(false);
  };

  const handleDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setIsDragging(false);
    const file = event.dataTransfer.files[0];
    if (file) {
      handleUploadFile(file);
    }
  };

  const currentSnapshot = loaded?.snapshots[step] ?? null;

  return (
    <div
      className={`app-shell ${isDragging ? "is-dragging" : ""}`}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <a href="#main-heading" className="skip-link visually-hidden">
        Skip to crash player
      </a>

      <HeaderBar
        scenarios={BUNDLED_SCENARIOS}
        activeScenarioId={activeScenarioId}
        customFileName={loaded?.customFileName ?? null}
        activeSummary={loaded?.summary ?? DEFAULT_SCENARIO.summary}
        activeSource={loaded?.source ?? DEFAULT_SCENARIO.source}
        onSelectScenario={(id) => void loadBundledScenario(id)}
        onUploadFile={handleUploadFile}
      />

      <main className="main-content">
        {error && (
          <div className="error-banner" role="alert">
            <strong>Could not load recording:</strong> {error}
          </div>
        )}

        {currentSnapshot ? (
          <>
            <PlaybackControls
              step={step}
              totalSteps={totalSteps}
              isPlaying={isPlaying}
              speed={speed}
              milestones={milestones}
              onStepChange={(next) => {
                setIsPlaying(false);
                goToStep(next);
              }}
              onBack={handleBack}
              onNext={handleNext}
              onTogglePlay={handleTogglePlay}
              onSpeedChange={setSpeed}
            />

            <StoryBanner snapshot={currentSnapshot} isPlaying={isPlaying} />

            <div className="workspace-grid">
              <div className="workspace-primary">
                <TreeAndPagesPanel snapshot={currentSnapshot} />
                <TransactionsPanel snapshot={currentSnapshot} />
              </div>
              <aside className="workspace-secondary" aria-label="Memory and safety log">
                <MemoryAndLogPanel snapshot={currentSnapshot} />
              </aside>
            </div>
          </>
        ) : (
          !error && (
            <div className="loading-state" role="status">
              Loading recorded engine events…
            </div>
          )
        )}
      </main>

      <footer className="site-footer">
        <p>
          All recordings are real outputs from{" "}
          <a
            href="https://github.com/MoviaQ/crashdb"
            target="_blank"
            rel="noreferrer"
          >
            crashdb
          </a>{" "}
          running against its simulated power-loss disk. Drop any{" "}
          <span className="mono">.jsonl</span> recording onto this page to
          replay it.
        </p>
      </footer>
    </div>
  );
}
