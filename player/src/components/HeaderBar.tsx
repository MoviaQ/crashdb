import { useRef } from "react";
import type { ChangeEvent } from "react";
import type { BundledScenario } from "../scenarios";
import { UploadIcon } from "./Icons";

interface HeaderBarProps {
  readonly scenarios: readonly BundledScenario[];
  readonly activeScenarioId: string;
  readonly customFileName: string | null;
  readonly activeSummary: string;
  readonly activeSource: string;
  readonly onSelectScenario: (id: string) => void;
  readonly onUploadFile: (file: File) => void;
}

export function HeaderBar({
  scenarios,
  activeScenarioId,
  customFileName,
  activeSummary,
  activeSource,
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
    <header className="site-header">
      <div className="header-top">
        <div className="brand-block">
          <h1 id="main-heading" tabIndex={-1}>
            crashdb <span className="brand-divider" aria-hidden="true">/</span>{" "}
            <span className="brand-sub">Crash Recovery Player</span>
          </h1>
          <p className="promise-line">
            Kill the power mid-write. Everything confirmed survives; anything
            unfinished disappears cleanly.
          </p>
        </div>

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
        <div className="scenario-meta">
          <p className="scenario-summary">{activeSummary}</p>
          <span className="scenario-source mono">{activeSource}</span>
        </div>
      </nav>
    </header>
  );
}
