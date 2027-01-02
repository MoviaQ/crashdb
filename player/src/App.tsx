import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { DragEvent } from "react";
import { HeaderBar } from "./components/HeaderBar";
import { MemoryAndLogPanel } from "./components/MemoryAndLogPanel";
import { OverviewPage } from "./components/OverviewPage";
import { PlaybackControls } from "./components/PlaybackControls";
import { StoryBanner } from "./components/StoryBanner";
import { TopBar } from "./components/TopBar";
import { TransactionsPanel } from "./components/TransactionsPanel";
import { TreeAndPagesPanel } from "./components/TreeAndPagesPanel";
import { parseRecording } from "./engine/parser";
import { buildTimeline } from "./engine/replay";
import type { ParsedRecording, PlayerSnapshot } from "./engine/types";
import { buildHash, parseHash, routesEqual } from "./routing";
import type { AppRoute } from "./routing";
import { BUNDLED_SCENARIOS } from "./scenarios";

interface LoadedData {
  readonly recording: ParsedRecording;
  readonly snapshots: readonly PlayerSnapshot[];
  readonly title: string;
  readonly summary: string;
  readonly source: string;
  readonly customFileName: string | null;
}

const DEFAULT_SCENARIO = BUNDLED_SCENARIOS[0];

export function App() {
  const [route, setRoute] = useState<AppRoute>(() => {
    const initial = parseHash(window.location.hash);
    if (initial.view === "custom") {
      return { view: "player", scenarioId: DEFAULT_SCENARIO.id };
    }
    return initial;
  });
  const [activeScenarioId, setActiveScenarioId] = useState<string>(() => {
    const initial = parseHash(window.location.hash);
    return initial.view === "player" ? initial.scenarioId : DEFAULT_SCENARIO.id;
  });
  const [loaded, setLoaded] = useState<LoadedData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [step, setStep] = useState(0);
  const [isPlaying, setIsPlaying] = useState(false);
  const [speed, setSpeed] = useState(1);
  const [isDragging, setIsDragging] = useState(false);
  const loadSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const routeRef = useRef<AppRoute>(route);
  routeRef.current = route;

  const isPlayerView = route.view !== "overview";
  const requestedScenarioId =
    route.view === "player" ? route.scenarioId : null;

  const navigate = useCallback((nextRoute: AppRoute) => {
    const targetHash = buildHash(nextRoute);
    if (window.location.hash !== targetHash) {
      window.location.hash = targetHash;
    }
    setRoute((prev) => (routesEqual(prev, nextRoute) ? prev : nextRoute));
    if (nextRoute.view === "overview") {
      loadSeqRef.current += 1;
      abortRef.current?.abort();
      abortRef.current = null;
      setIsPlaying(false);
      document.title = "crashdb — wind-up systems";
    }
    window.scrollTo({ top: 0, behavior: "instant" });
  }, []);

  useEffect(() => {
    const onHashChange = () => {
      const next = parseHash(window.location.hash);
      setRoute((prev) => (routesEqual(prev, next) ? prev : next));
      if (next.view === "overview") {
        loadSeqRef.current += 1;
        abortRef.current?.abort();
        abortRef.current = null;
        setIsPlaying(false);
        document.title = "crashdb — wind-up systems";
      }
    };
    window.addEventListener("hashchange", onHashChange);
    return () => window.removeEventListener("hashchange", onHashChange);
  }, []);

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
      const response = await fetch(scenario.file, {
        signal: controller.signal,
      });
      if (!response.ok) {
        throw new Error(
          `Could not fetch ${scenario.file} (HTTP ${response.status}).`,
        );
      }
      const text = await response.text();
      if (
        controller.signal.aborted ||
        loadSeqRef.current !== seq ||
        routeRef.current.view !== "player"
      ) {
        return;
      }
      const recording = parseRecording(text);
      const snapshots = buildTimeline(recording);
      setLoaded({
        recording,
        snapshots,
        title: scenario.title,
        summary: scenario.summary,
        source: scenario.source,
        customFileName: null,
      });
      setStep(0);
      document.title = `${scenario.shortTitle} | crashdb`;
    } catch (err) {
      if (
        controller.signal.aborted ||
        loadSeqRef.current !== seq ||
        routeRef.current.view !== "player"
      ) {
        return;
      }
      setError(
        err instanceof Error ? err.message : "Failed to load recording.",
      );
    }
  }, []);

  useEffect(() => {
    if (route.view === "overview") {
      loadSeqRef.current += 1;
      abortRef.current?.abort();
      abortRef.current = null;
      document.title = "crashdb — wind-up systems";
      return;
    }
    if (requestedScenarioId !== null) {
      void loadBundledScenario(requestedScenarioId);
    }
  }, [route.view, requestedScenarioId, loadBundledScenario]);

  useEffect(() => {
    return () => {
      abortRef.current?.abort();
    };
  }, []);

  const handleSelectScenario = useCallback(
    (id: string) => {
      navigate({ view: "player", scenarioId: id });
    },
    [navigate],
  );

  const handleUploadFile = useCallback(
    (file: File) => {
      loadSeqRef.current += 1;
      const seq = loadSeqRef.current;
      abortRef.current?.abort();
      abortRef.current = null;
      setIsPlaying(false);
      setError(null);
      navigate({ view: "custom" });
      file
        .text()
        .then((text) => {
          if (loadSeqRef.current !== seq || routeRef.current.view !== "custom") {
            return;
          }
          const recording = parseRecording(text);
          const snapshots = buildTimeline(recording);
          setLoaded({
            recording,
            snapshots,
            title: file.name,
            summary: `Loaded ${recording.events.length} recorded engine events from "${file.name}".`,
            source: `custom file (${recording.events.length} events)`,
            customFileName: file.name,
          });
          setStep(0);
          document.title = `${file.name} | crashdb`;
        })
        .catch((err) => {
          if (loadSeqRef.current !== seq || routeRef.current.view !== "custom") {
            return;
          }
          setError(
            err instanceof Error
              ? `Could not parse "${file.name}": ${err.message}`
              : `Could not read "${file.name}".`,
          );
        });
    },
    [navigate],
  );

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
    if (!isPlaying || totalSteps === 0 || !isPlayerView) {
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
  }, [isPlaying, isPlayerView, speed, totalSteps]);

  const milestones = useMemo(
    () => loaded?.recording.milestones ?? [],
    [loaded],
  );

  const keyActionsRef = useRef({
    isPlayerView,
    goToStep,
    handleBack,
    handleNext,
    handleTogglePlay,
    milestones,
    totalSteps,
  });
  keyActionsRef.current = {
    isPlayerView,
    goToStep,
    handleBack,
    handleNext,
    handleTogglePlay,
    milestones,
    totalSteps,
  };

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const actions = keyActionsRef.current;
      if (!actions.isPlayerView) {
        return;
      }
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
      className={`wu-shell ${isDragging ? "is-dragging" : ""}`}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <a
        href="#main-heading"
        className="skip-link visually-hidden"
        onClick={(e) => {
          e.preventDefault();
          document.getElementById("main-heading")?.focus();
        }}
      >
        Skip to content
      </a>

      <TopBar route={route} onNavigate={navigate} />

      {!isPlayerView ? (
        <OverviewPage
          scenarios={BUNDLED_SCENARIOS}
          onOpenScenario={(id) => navigate({ view: "player", scenarioId: id })}
          onUploadFile={handleUploadFile}
        />
      ) : (
        <main id="main-content" className="player-main">
          <HeaderBar
            scenarios={BUNDLED_SCENARIOS}
            activeScenarioId={activeScenarioId}
            activeTitle={loaded?.title ?? DEFAULT_SCENARIO.title}
            customFileName={loaded?.customFileName ?? null}
            activeSummary={loaded?.summary ?? DEFAULT_SCENARIO.summary}
            activeSource={loaded?.source ?? DEFAULT_SCENARIO.source}
            onBackToOverview={() => navigate({ view: "overview" })}
            onSelectScenario={handleSelectScenario}
            onUploadFile={handleUploadFile}
          />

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
                <aside
                  className="workspace-secondary"
                  aria-label="Memory and safety log"
                >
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
      )}

      <footer className="wu-foot">
        <div className="wu-foot-inner">
          <p className="wu-foot-brand">crashdb</p>
          <p className="wu-foot-small">
            Real engine recordings against a simulated power-loss disk · drop
            any <span className="mono">.jsonl</span> file to replay
          </p>
          <p className="wu-foot-small">
            <a
              href="https://github.com/MoviaQ/crashdb"
              target="_blank"
              rel="noopener noreferrer"
              className="wu-inline-link"
            >
              github.com/MoviaQ/crashdb ↗
            </a>
          </p>
        </div>
      </footer>
    </div>
  );
}
