import { BUNDLED_SCENARIOS } from "./scenarios";

export type AppRoute =
  | { readonly view: "overview" }
  | { readonly view: "player"; readonly scenarioId: string }
  | { readonly view: "custom" };

const DEFAULT_SCENARIO_ID = BUNDLED_SCENARIOS[0].id;

function safeDecode(segment: string): string | null {
  try {
    return decodeURIComponent(segment);
  } catch {
    return null;
  }
}

export function routesEqual(a: AppRoute, b: AppRoute): boolean {
  if (a.view !== b.view) {
    return false;
  }
  if (a.view === "player" && b.view === "player") {
    return a.scenarioId === b.scenarioId;
  }
  return true;
}

export function parseHash(hash: string): AppRoute {
  const cleaned = hash.replace(/^#\/?/, "").trim();
  if (cleaned === "" || cleaned === "overview") {
    return { view: "overview" };
  }
  if (cleaned === "player") {
    return { view: "player", scenarioId: DEFAULT_SCENARIO_ID };
  }
  if (cleaned === "player/custom") {
    return { view: "custom" };
  }
  if (cleaned.startsWith("player/")) {
    const candidate = safeDecode(cleaned.slice("player/".length));
    const match =
      candidate === null
        ? undefined
        : BUNDLED_SCENARIOS.find((s) => s.id === candidate);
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
  if (route.view === "custom") {
    return "#/player/custom";
  }
  return `#/player/${encodeURIComponent(route.scenarioId)}`;
}
