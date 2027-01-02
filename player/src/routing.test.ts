import { describe, expect, it } from "vitest";
import { buildHash, parseHash, routesEqual } from "./routing";

describe("hash routing", () => {
  it("parses overview, player, custom, and malformed routes cleanly", () => {
    expect(parseHash("")).toEqual({ view: "overview" });
    expect(parseHash("#/")).toEqual({ view: "overview" });
    expect(parseHash("#/overview")).toEqual({ view: "overview" });
    expect(parseHash("#/player")).toEqual({
      view: "player",
      scenarioId: "tree-split-and-refusal",
    });
    expect(parseHash("#/player/mid-commit-crash")).toEqual({
      view: "player",
      scenarioId: "mid-commit-crash",
    });
    expect(parseHash("#/player/custom")).toEqual({ view: "custom" });
    expect(parseHash("#/player/nonexistent")).toEqual({
      view: "player",
      scenarioId: "tree-split-and-refusal",
    });
    expect(parseHash("#/player/%E0%A4%A")).toEqual({
      view: "player",
      scenarioId: "tree-split-and-refusal",
    });
    expect(parseHash("#/unknown-path")).toEqual({ view: "overview" });
  });

  it("builds round-trip hashes and compares routes", () => {
    expect(buildHash({ view: "overview" })).toBe("#/");
    expect(buildHash({ view: "custom" })).toBe("#/player/custom");
    expect(
      buildHash({ view: "player", scenarioId: "checkpoint-crash" }),
    ).toBe("#/player/checkpoint-crash");
    expect(
      routesEqual(
        { view: "player", scenarioId: "mid-commit-crash" },
        { view: "player", scenarioId: "mid-commit-crash" },
      ),
    ).toBe(true);
    expect(
      routesEqual(
        { view: "player", scenarioId: "mid-commit-crash" },
        { view: "player", scenarioId: "checkpoint-crash" },
      ),
    ).toBe(false);
  });
});
