import { useRef } from "react";
import type { ChangeEvent } from "react";
import type { BundledScenario } from "../scenarios";
import { UploadIcon } from "./Icons";

interface HeaderBarProps {
  readonly scenarios: readonly BundledScenario[];
  readonly activeScenarioId: string;
  readonly activeTitle: string;
  readonly customFileName: string | null;
  readonly activeSummary: string;
  readonly activeSource: string;
  readonly onBackToOverview: () => void;
  readonly onSelectScenario: (id: string) => void;
  readonly onUploadFile: (file: File) => void;
}

export function HeaderBar({
  scenarios,
  activeScenarioId,
  activeTitle,
  customFileName,
  activeSummary,
  activeSource,
  onBackToOverview,
  onSelectScenario,
  onUploadFile,
}: HeaderBarProps) {
  const fileInputRef = useRef<HTMLInputElement>(null);

  const handleFileChange = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (file) {
      onUploadFile(file);
      event.target.value = "";
    }
  };

  return (
    <header className="player-header">
      <div className="player-header-top">
        <a
          href="#/"
          className="back-overview-link"
          onClick={(e) => {
            e.preventDefault();
            onBackToOverview();
          }}
        >
          <span aria-hidden="true">←</span> Back to overview
        </a>

        <div className="header-actions">
          <input
            ref={fileInputRef}
            type="file"
            accept=".jsonl,.log,.txt,application/x-ndjson"
            onChange={handleFileChange}
            className="visually-hidden"
            id="jsonl-upload"
            aria-label="Load a custom crashdb event journal file"
          />
          <button
            type="button"
            className="btn btn-secondary"
            onClick={() => fileInputRef.current?.click()}
          >
            <UploadIcon />
            <span>Load .jsonl</span>
          </button>
        </div>
      </div>

      <div className="player-title-block">
        <h1 id="main-heading" tabIndex={-1}>
          {customFileName !== null ? customFileName : activeTitle}
        </h1>
        <div className="scenario-meta">
          <p className="scenario-summary">{activeSummary}</p>
          <span className="scenario-source mono">{activeSource}</span>
        </div>
      </div>

      <nav className="scenario-nav" aria-label="Recorded crash scenarios">
        <div className="scenario-tabs">
          {scenarios.map((scenario) => {
            const selected =
              customFileName === null && scenario.id === activeScenarioId;
            return (
              <button
                key={scenario.id}
                type="button"
                className={
                  selected ? "scenario-tab is-active" : "scenario-tab"
                }
                aria-pressed={selected}
                onClick={() => onSelectScenario(scenario.id)}
              >
                {scenario.shortTitle}
              </button>
            );
          })}
          {customFileName !== null && (
            <span className="scenario-tab is-active is-custom">
              Custom: {customFileName}
            </span>
          )}
        </div>
      </nav>
    </header>
  );
}
