import { BUNDLED_SCENARIOS } from "./scenarios";

export type AppRoute =
  | { readonly view: "overview" }
  | { readonly view: "player"; readonly scenarioId: string };

const DEFAULT_SCENARIO_ID = BUNDLED_SCENARIOS[0].id;

export function parseHash(hash: string): AppRoute {
  const cleaned = hash.replace(/^#\/?/, "").trim();
  if (cleaned === "" || cleaned === "overview") {
    return { view: "overview" };
  }
  if (cleaned === "player") {
    return { view: "player", scenarioId: DEFAULT_SCENARIO_ID };
  }
  if (cleaned.startsWith("player/")) {
    const candidate = decodeURIComponent(cleaned.slice("player/".length));
    const match = BUNDLED_SCENARIOS.find((s) => s.id === candidate);
    return {
      view: "player",
      scenarioId: match ? match.id : DEFAULT_SCENARIO_ID,
    };
  }
  return { view: "overview" };
}

export function buildHash(route: AppRoute): string {
  if (route.view === "overview") {
    return "#/";
  }
  return `#/player/${encodeURIComponent(route.scenarioId)}`;
}
