# Tool-retry warnings

Enable the advisory detector with `scram serve --db scram.db --routes examples/routes.toml --warn-tool-retries`. It defaults to off and runs locally without embeddings. Warnings appear in the dashboard feed and in `scram inspect --db scram.db --session SESSION`.

## Evidence

Scram registers provider tool IDs when a successful JSON response or complete SSE turn settles. It observes OpenAI tool-role messages with a `tool_call_id`, and Anthropic user-role `tool_result` blocks with a `tool_use_id`, in subsequent validated requests. The session, originating node and dialect must match. The application can return parallel tool results in any order. Issuing three searches alone produces no warning.

| Supplied result | Classification |
|---|---|
| Anthropic `is_error: true` | Error, regardless of accompanying prose |
| Exactly `{"ok":false}` or `{"ok":true}` | Error or success respectively |
| Whitespace-only text, an empty array, or exactly `{"results":[]}` | Empty |
| Exactly `{"results":[...]}` with at least one item | Success |
| Other content | Unknown |

The application shapes can be JSON values or JSON encoded as text. A single text block is unwrapped. Ordinary prose (including the word “error”), multipart or media results, extra envelope fields, missing content and malformed markers supply no qualifying evidence. Legacy calls without a provider ID, server-executed tools without a client result, missing results and ambiguous IDs cannot establish failure. LLM HTTP/transport errors and interrupted SSE turns supply no retry invocation. A complete upstream ID must be 1–256 bytes; conflicting ID values for one streamed tool slot are ambiguous.

## Matching

Within the existing window of 32 completed tool invocations per session/node, Scram considers successive invocations of the same tool in settlement order. Within a turn it uses the exact detector's tool order. A warning requires three distinct invocations with error or empty outcomes and two qualifying argument edits.

- Arguments must be JSON objects with the same keys. All fields except one of `q`, `query`, or `search` must compare equal under the exact detector's structured JSON comparison. Object key order is immaterial and array order is significant.
- Both query values must be nonempty strings of at most 512 bytes. ASCII case or whitespace changes qualify. One word may be added, removed or replaced if at least two other words stay in order. A change to a word containing a digit breaks the match.
- A changed page, cursor, filter, structure, or substantially different query starts a new run. Identical arguments remain the exact breaker's responsibility. A success, unknown or currently missing outcome separates runs. A late result can fill a gap while its invocation remains in the window. Intervening tools with a different name have their own runs.

When a run first qualifies, the warning names its first three origins, the classifications and both edits. The zero-based slot counted from the end of the original tool batch distinguishes invocations sharing a call ID. Further extensions and historical replays produce one warning for that run. Conflicting classifications for one ID become unknown. A later contradiction does not erase an already observed warning. Similar searches can be intentional; the warning only requests review.

## Storage and delivery

Scram classifies at most the 128 most recent distinct valid result IDs per request, checking older copies of those IDs for conflicts. Correlation retains at most 32 live ID bindings per session/node/dialect. It reuses the exact detector's existing argument history. The new SQLite records store scoped SHA-256 ID digests, call/slot references, outcome and warning metadata. They contain no raw provider IDs, argument values, results or prompts. A disk index retains one digest per distinct scoped ID to detect ambiguous reuse even after window eviction. Warnings and live correlation survive restart.

SSE processing captures ID metadata alongside the existing tool assembly. Settlement commits the binding with accounting before releasing the terminal marker. Request-side classification and comparison run on blocking workers when a result arrives. A warning never sets a breaker, reserves funds or changes usage.
