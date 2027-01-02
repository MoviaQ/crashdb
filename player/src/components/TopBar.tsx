import type { AppRoute } from "../routing";

interface TopBarProps {
  readonly route: AppRoute;
  readonly onNavigate: (route: AppRoute) => void;
}

export function TopBar({ route, onNavigate }: TopBarProps) {
  return (
    <header className="wu-top">
      <div className="wu-top-inner">
        <a
          href="#/"
          className="wu-brand"
          onClick={(e) => {
            e.preventDefault();
            onNavigate({ view: "overview" });
          }}
        >
          <span className="wu-brand-word">crashdb</span>
          <span className="wu-brand-sep" aria-hidden="true">
            /
          </span>
          <span className="wu-brand-sub">wind-up systems</span>
        </a>

        <nav className="wu-nav" aria-label="Primary">
          <a
            href="#/"
            className={
              route.view === "overview" ? "wu-nav-link is-current" : "wu-nav-link"
            }
            aria-current={route.view === "overview" ? "page" : undefined}
            onClick={(e) => {
              e.preventDefault();
              onNavigate({ view: "overview" });
            }}
          >
            overview
          </a>
          <a
            href="#/player"
            className={
              route.view !== "overview"
                ? "wu-nav-link is-current"
                : "wu-nav-link"
            }
            aria-current={route.view !== "overview" ? "page" : undefined}
            onClick={(e) => {
              e.preventDefault();
              onNavigate({
                view: "player",
                scenarioId:
                  route.view === "player"
                    ? route.scenarioId
                    : "tree-split-and-refusal",
              });
            }}
          >
            player <span aria-hidden="true">→</span>
          </a>
          <a
            href="https://github.com/MoviaQ/crashdb"
            target="_blank"
            rel="noopener noreferrer"
            className="wu-nav-link"
          >
            github <span aria-hidden="true">↗</span>
          </a>
        </nav>
      </div>
    </header>
  );
}
