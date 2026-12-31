# 0021: The event player is written in React and TypeScript

Date: 2026-12-31 · Status: accepted (Maciej)

## Context

[Decision 0003](0003-event-player-instead-of-live-visualizer.md) chose a static
player of recorded events. [`docs/PLAN.md`](../PLAN.md) left open whether to write
it in React with TypeScript or in plain JavaScript, until the player was due
(CD-020).

## Decision

The player is written in React with TypeScript.

## Consequences

- The player needs a build step and its own dependencies before GitHub Pages can
  serve it.
- The engine and its event journal do not change.
