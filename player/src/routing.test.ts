import { describe, expect, it } from "vitest";
import { buildHash, parseHash } from "./routing";

describe("hash routing", () => {
  it("parses overview and player routes cleanly", () => {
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
    expect(parseHash("#/player/nonexistent")).toEqual({
      view: "player",
      scenarioId: "tree-split-and-refusal",
    });
    expect(parseHash("#/unknown-path")).toEqual({ view: "overview" });
  });

  it("builds round-trip hashes", () => {
    expect(buildHash({ view: "overview" })).toBe("#/");
    expect(
      buildHash({ view: "player", scenarioId: "checkpoint-crash" }),
    ).toBe("#/player/checkpoint-crash");
  });
});
