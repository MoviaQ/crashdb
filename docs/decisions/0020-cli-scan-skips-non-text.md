# 0020: CLI scan skips non-text entries and reports the count

Date: 2026-12-24 · Status: accepted

## Context

[Decision 0012](0012-agent-request-format.md) defines text-only JSON
requests and the `not_text` error when a stored key or value is not valid
UTF-8. [Decision 0019](0019-history-entry-format.md) exposes history entries
to scans, and one of them (`_history/<tx_id>/0000`) has a binary value. The
CLI aborted the whole scan with `not_text` as soon as it met that header, so
the default `{"scan": {}}` stopped working after the first goal-bearing write.

## Decision

A scan returns every entry whose key and value are valid UTF-8 as before.
Entries with a non-UTF-8 key or value are skipped, and the answer carries
their count in a `skipped` field (0 when nothing was skipped):

```json
{"ok": true, "items": [{"key": "price/42", "value": "59"}], "skipped": 1}
```

`get` and `history` keep returning `not_text` when the value they must show is
not text. This is the behaviour approved by Maciej on 2026-12-24 for CD-033;
binary values in JSON (`value_base64`) stay in version 2.
