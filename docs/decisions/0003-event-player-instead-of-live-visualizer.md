# 0003: Player of recorded events instead of a live visualizer

Date: 2026-12-20 · Status: accepted

## Context

The MVP plan assumed a visualizer connected live to the running database (HTTP
and WebSocket). The first version is meant to show the main promise to a person
outside IT too, in less than a minute.

## Considered

1. **Only a terminal recording.** Almost free, but readable mainly to programmers.
2. **A player of recorded events.** The engine writes an event journal, and a web
   page replays it step by step. It does not connect to the database.
3. **A live visualizer.** The most impressive, but it requires a server, constant
   streaming of events and handling a dropped connection.

## Decision

Option 2. The engine writes an event journal (transactions, page writes, WAL,
crash, successive recovery steps) to a file. A static page replays it with "next"
and "back" buttons and shows the tree, pages and WAL. The page lives on GitHub
Pages, with a link in the README. A terminal recording is an extra.

## Why

- Almost the same effect as a live version, with no server and no connections.
- Anyone can open the demo from a link, without installing anything.
- The event journal helps find bugs: a failed crash test can be replayed step by
  step.
- The strongest show is a real scenario from the crash tests in CI, not a prepared
  presentation.

## Cost and limits

- There is no "kill now" button live; we show recorded crashes.
- The event journal format becomes a contract between the engine and the page.
- A live version can be added later on the same event journal.
- The page technology (React + TypeScript or plain JavaScript) is to be decided at
  the visualizer stage.
