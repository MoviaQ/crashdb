# 0001: Rust engine instead of Go

Date: 2026-12-19 · Status: accepted

## Context

The MVP plan proposed Go. AI writes most of the engine code, and I (Maciej)
supervise the architecture. The project is meant to show that I can deliver a
well-designed system with AI's help.

## Considered

- **Go**: simple, quick start, built-in tests.
- **Rust**: a strict compiler rejects many errors (for example data races) before
  the program runs.
- C/C++, Python: rejected (memory errors / weak at byte work).

## Decision

Rust for the engine. Visualizer: React + TypeScript (to be confirmed at the
visualizer stage).

## Why

The Rust compiler works like an extra reviewer of code written by AI. Speed is
not the reason: the bottleneck is writing to disk (`fsync`), not the language.

## Cost

Code is harder to read. I accept that because I supervise the assumptions and
evidence (tests), not every line.
