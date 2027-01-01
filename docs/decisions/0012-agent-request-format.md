# 0012: Agent request format and the language of the project

Date: 2026-12-23 · Status: accepted

## Context

Goal and condition are part of the MVP (decision 0004), but we had not said what
a request looks like, or which language names and messages use.

## Considered

1. **JSON.** Agents write it well; several changes and special characters are
   unambiguous.
2. **Text commands** (`put price/42 59 --if 69`). Easier to type by hand,
   fragile with several changes and quoting.

## Decision

### Language

The project is international, so everything in it is in English: names, keys,
messages, code comments and documentation. The internal working board
`KANBAN.md` stays in Polish. History keys are `_history/…` (replaces
`_historia/…` in decision 0006). Existing Polish text is translated in CD-030.

### Requests

One JSON object is one request. A write request is one whole transaction.

```json
{"goal": "holiday discount",
 "changes": [
   {"put": "price/42", "value": "59", "if_value": "69"},
   {"put": "promo/42", "value": "holiday", "if_absent": true},
   {"delete": "draft/42"}
 ]}
```

- `goal` may be omitted unless the database requires it. An empty string counts
  as omitted.
- `if_value`: apply only if the current value equals this one.
- `if_absent: true`: apply only if the key does not exist.
- A change has at most one condition.
- A key appears at most once in a request, so conditions always refer to the
  state before the transaction.
- Deleting a missing key without a condition succeeds.
- Unknown or repeated fields are refused. A typo such as `if_vaule` must not
  turn into a write without a condition.

Reads never need a goal:

```json
{"get": "price/42"}
{"scan": {"from": "price/", "to": "price0"}}
{"history": "price/42"}
```

`from` is included, `to` is not.

### Responses

```json
{"ok": true, "tx": 57}
{"ok": true, "value": "59"}
{"ok": true, "value": null}
{"ok": true, "items": [{"key": "price/42", "value": "59"}]}
{"ok": true, "found": true, "tx": 57, "time": "2026-12-23T10:00:00Z",
 "goal_declared_by_agent": "holiday discount"}
{"ok": true, "found": false,
 "message": "No entry: the key was never changed, the change is older than the stored history, or it had no goal."}
```

### Refusals

```json
{"ok": false, "error": "condition_failed", "key": "price/42",
 "expected": "69", "actual": "65",
 "message": "The value has changed. Nothing was written."}
```

`error` is a stable code for programs, `message` is a sentence for people.
`null` in `expected` or `actual` means "no such key".

| Code | When |
|---|---|
| `invalid_request` | Bad JSON, unknown field, repeated key, two conditions |
| `condition_failed` | A condition does not hold |
| `limit_exceeded` | A limit from decision 0009; the message names it and by how much |
| `goal_required` | The database requires a goal and there is none |
| `reserved_key` | Writing or deleting a `_history/` key |
| `not_text` | A stored key or value is not valid UTF-8 |
| `read_only` | The database stopped accepting writes after a disk error |
| `commit_unknown` | The disk failed during commit: the change may or may not be saved. Check before retrying |
| `storage_error` | Any other disk or damage error |

Every code except `commit_unknown` means that nothing was written.

### Text only, for now

Keys and values in JSON are strings, so UTF-8 text. Limits count bytes. The
library itself accepts any bytes. Binary data in JSON comes later (for example a
`value_base64` field); it is listed under version 2 in `KANBAN.md`.

### Additions from CD-033 (approved by Maciej, 2026-12-25)

- A scan skips entries whose key or value is not valid UTF-8 and always returns
  the number of skipped entries:
  `{"ok": true, "items": [...], "skipped": 1}`. `get` and `history` still return
  `not_text` when the stored value is not UTF-8.
- `condition_failed` keeps its fields when a stored value is not text:
  `expected` and `actual` are a string, `null` (no such key), or
  `{"not_text": true}`. Its message is `The value has changed. Nothing was
  written.`
- When opening found and repaired a missing or damaged confirmation mark, the
  response gains `"mark_problem": "missing" | "damaged" | "unreadable: <kind>"`.
  The `check` and `settings` text commands print a warning line instead.
- `crashdb-cli` exit status: `0` only when the response has `"ok": true` or a
  text command succeeds; `1` for every `"ok": false`, usage error or failed text
  command. On a closed stdout pipe, a successful response or command exits `0`
  without a message, and a refusal or failed command exits `1` without a message
  (clarified in CD-040, approved by Maciej, 2026-12-31).
- A write request with an empty `changes` array is `invalid_request`.
  `if_absent` may only be `true`; `false` or a non-boolean value is
  `invalid_request`.

## Not covered

- How the command line program receives a request and which JSON library it
  uses: CD-014.
- Creating, checking and configuring a database: commands for people, CD-014.
- "Did you mean `orders/42`?" hints and response budgets: version 2.

## Cost and limits

- To change the same key twice, send two transactions.
- A scan returns the whole range until response budgets exist.
- Typing JSON by hand is less comfortable than typing commands.
- `crashdb-cli` caps request input read from stdin or `--file` at 16 MiB
  (16,777,216 bytes), which exceeds a worst-case `\u00xx`-escaped 1000-change
  transaction with `if_value` on every change; larger input is refused with
  `invalid_request`. Structural validation runs before opening the database.
