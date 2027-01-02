import { useRef } from "react";
import type { ChangeEvent } from "react";
import type { BundledScenario } from "../scenarios";

interface OverviewPageProps {
  readonly scenarios: readonly BundledScenario[];
  readonly onOpenScenario: (scenarioId: string) => void;
  readonly onUploadFile: (file: File) => void;
}

export function OverviewPage({
  scenarios,
  onOpenScenario,
  onUploadFile,
}: OverviewPageProps) {
  const fileInputRef = useRef<HTMLInputElement>(null);

  const handleFileChange = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    if (file) {
      onUploadFile(file);
      event.target.value = "";
    }
  };

  return (
    <main id="main-content" className="wu-main">
      <section className="wu-hero" aria-labelledby="main-heading">
        <div className="wu-hero-head">
          <h1 id="main-heading" className="wu-mega" tabIndex={-1}>
            <span className="wu-mega-line">crashdb</span>
            <span className="wu-mega-line wu-mega-italic">
              survives the power cut.
            </span>
          </h1>

          <div className="wu-hero-intro">
            <p className="wu-lead">
              A small key–value database written from scratch in Rust. Once it
              answers <em>committed</em>, killing the process or cutting power
              mid-write cannot erase your data — and any unfinished transaction
              disappears without leaving damage.
            </p>
            <div className="wu-cta-row">
              <a
                href={`#/player/${scenarios[0]?.id ?? "tree-split-and-refusal"}`}
                className="wu-action-row"
                onClick={(e) => {
                  e.preventDefault();
                  onOpenScenario(
                    scenarios[0]?.id ?? "tree-split-and-refusal",
                  );
                }}
              >
                <span>Open the interactive crash player</span>
                <span className="wu-arrow" aria-hidden="true">
                  →
                </span>
              </a>
            </div>
          </div>
        </div>

        <figure className="wu-diagram">
          <svg
            viewBox="0 0 760 154"
            className="wu-sketch"
            role="img"
            aria-labelledby="sketch-caption"
          >
            <g
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <rect x="8" y="34" width="144" height="68" rx="6" fill="#faf9f6" />
              <line x1="152" y1="68" x2="196" y2="68" />
              <polyline points="189,62 197,68 189,74" />

              <rect
                x="202"
                y="34"
                width="156"
                height="68"
                rx="6"
                fill="#faf9f6"
              />
              <line x1="358" y1="68" x2="402" y2="68" />
              <polyline points="395,62 403,68 395,74" />

              <rect
                x="408"
                y="34"
                width="156"
                height="68"
                rx="6"
                fill="#faf9f6"
              />
              <line
                x1="564"
                y1="68"
                x2="608"
                y2="68"
                strokeDasharray="5 5"
              />
              <polyline points="601,62 609,68 601,74" />

              <rect
                x="614"
                y="34"
                width="138"
                height="68"
                rx="6"
                fill="#faf9f6"
                stroke="#0040ca"
              />
            </g>

            <g textAnchor="middle" fill="currentColor">
              <text x="80" y="62" className="sketch-title">
                Agent write
              </text>
              <text x="80" y="84" className="sketch-sub">
                goal + condition
              </text>

              <text x="280" y="62" className="sketch-title">
                Safety log
              </text>
              <text x="280" y="84" className="sketch-sub">
                data.wal + fsync
              </text>

              <text x="486" y="62" className="sketch-title">
                B+ tree pages
              </text>
              <text x="486" y="84" className="sketch-sub">
                copy-on-write 4 KB
              </text>

              <text x="683" y="62" className="sketch-title sketch-accent">
                Safe restart
              </text>
              <text x="683" y="84" className="sketch-sub">
                all or nothing
              </text>
            </g>

            <text x="80" y="20" textAnchor="middle" className="sketch-step">
              1. intent
            </text>
            <text x="280" y="20" textAnchor="middle" className="sketch-step">
              2. durable
            </text>
            <text x="486" y="20" textAnchor="middle" className="sketch-step">
              3. checkpoint
            </text>
            <text x="683" y="20" textAnchor="middle" className="sketch-step">
              4. crash proof
            </text>
          </svg>
          <figcaption id="sketch-caption">
            sketch of how it works: goal → safety log flushed to disk →
            copy-on-write pages → full recovery after power loss
          </figcaption>
        </figure>
      </section>

      <hr className="wu-rule" aria-hidden="true" />

      <section className="wu-section" id="how-it-works" aria-labelledby="promise-heading">
        <div className="wu-sec-head">
          <h2 id="promise-heading">Promise.</h2>
          <p className="wu-sec-sub">Three rules, tested on every crash.</p>
        </div>

        <div className="wu-copy-column">
          <p>
            Most crashes happen in the worst millisecond: half of a file is
            written, memory vanishes, and the database wakes up half-updated.
            crashdb avoids that by appending every transaction to a checksummed
            safety log (<code>data.wal</code>) and flushing it with{" "}
            <code>fsync</code> before saying <em>committed</em>.
          </p>
          <p>
            Later, checkpoints rebuild changed 4 KB B+ tree pages in brand-new
            slots on disk (copy-on-write), leaving the previous version whole
            until a superblock flips. Every recording in the player below is a
            real event log captured directly from the Rust engine under a
            simulated power-loss disk.
          </p>

          <details className="wu-details">
            <summary>What you can inspect in the player</summary>
            <ul>
              <li>
                <strong>B+ tree &amp; disk pages (data.db)</strong> — both
                superblock slots, internal separators, leaf keys, and new
                copy-on-write pages staged during checkpoints.
              </li>
              <li>
                <strong>Page cache (RAM)</strong> — fixed-size volatile frames
                that load, evict, and wipe cleanly to empty the instant power
                cuts.
              </li>
              <li>
                <strong>Safety log &amp; confirmation mark</strong> — buffered
                vs. fsynced bytes in <code>data.wal</code> and the{" "}
                <code>data.mark</code> guard against silent loss of confirmed
                data.
              </li>
              <li>
                <strong>Transactions &amp; agent goals</strong> — why each
                change was made, compare-and-set refusals, and which writes
                survived or vanished on restart.
              </li>
            </ul>
          </details>

          <details className="wu-details">
            <summary>What crashdb does not promise</summary>
            <ul>
              <li>
                Recovering data after disk corruption — damage is detected and
                reported, never hidden, but there is no second copy.
              </li>
              <li>
                Protection against storage hardware that lies about{" "}
                <code>fsync</code>.
              </li>
              <li>
                Guaranteed delivery of the reply if power cuts right after{" "}
                <code>fsync</code> — the client gets an unknown outcome and
                reopens to check (shown in the fourth scenario).
              </li>
            </ul>
          </details>
        </div>
      </section>

      <hr className="wu-rule" aria-hidden="true" />

      <section className="wu-section" id="scenarios" aria-labelledby="scenarios-heading">
        <div className="wu-sec-head wu-sec-head--right">
          <h2 id="scenarios-heading">Scenarios.</h2>
          <p className="wu-sec-sub">Real recordings from crash tests.</p>
        </div>

        <ul className="wu-scenario-list" role="list">
          {scenarios.map((scenario) => (
            <li key={scenario.id} className="wu-scenario-item">
              <div className="wu-scenario-top">
                <a
                  href={`#/player/${scenario.id}`}
                  className="wu-scenario-title"
                  onClick={(e) => {
                    e.preventDefault();
                    onOpenScenario(scenario.id);
                  }}
                >
                  {scenario.title}
                </a>
                <span className="wu-scenario-tag">{scenario.tag}</span>
              </div>
              <p className="wu-scenario-desc">{scenario.summary}</p>
              <div className="wu-scenario-foot">
                <span className="wu-scenario-outcome mono">
                  {scenario.outcome}
                </span>
                <a
                  href={`#/player/${scenario.id}`}
                  className="wu-scenario-cta"
                  onClick={(e) => {
                    e.preventDefault();
                    onOpenScenario(scenario.id);
                  }}
                >
                  Open in player <span aria-hidden="true">→</span>
                </a>
              </div>
            </li>
          ))}
        </ul>

        <div className="wu-upload-row">
          <input
            ref={fileInputRef}
            type="file"
            accept=".jsonl,.log,.txt,application/x-ndjson"
            onChange={handleFileChange}
            className="visually-hidden"
            id="overview-jsonl-upload"
            aria-label="Load a custom crashdb event journal file"
          />
          <button
            type="button"
            className="wu-action-row wu-action-btn"
            onClick={() => fileInputRef.current?.click()}
          >
            <span>Have your own .jsonl recording from crashdb? Load it in the player</span>
            <span className="wu-arrow" aria-hidden="true">
              ↗
            </span>
          </button>
        </div>
      </section>
    </main>
  );
}
