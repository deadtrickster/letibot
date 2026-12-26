# Byte-stable request bodies

A server we host may match a request against the previous one of the same conversation
(`x-session-id`, `prompt_cache_key`) by raw bytes, without parsing JSON, and snap back to the
last message boundary at the first mismatch. letibot's side of that contract, for the
chat-completions and responses builders (`crates/provider/src/openai.rs`, `responses.rs`):

- Top-level key order is fixed: `model`, `instructions` (responses only), `tools`, then
  `messages` / `input`, then everything per-request - `stream`, `stream_options`,
  `return_progress`, `priority`, `prompt_cache_key`, thinking and effort fields, sampling,
  `max_tokens`. The bytes before the message list change only when the model or the tool list
  does.
- Serialization is compact `serde_json` with `preserve_order`: no whitespace, one key order per
  message kind (`role` first, then `reasoning_content` when present, `content`, `tool_calls`), and
  numbers as parsed. Nothing per-request sits inside or before the list.
- History is append-only: turn N+1's body starts with turn N's bytes up to the end of turn N's
  last message. Tool-call arguments go out as the model's own text when it parses as an object.
  On a door we host, past reasoning is echoed and absent thoughts filled the same way whether or
  not the round thinks, so a cheap round does not reshape the history.

The order is the same on every door. A cloud API reads the body as JSON, so key order changes
nothing there; the echo and fill rule above applies only to doors we host.

`crates/provider/tests/byte_stable_bodies.rs` builds consecutive turns through both builders and
fails with the identical prefix length and the first divergence offset.

The fork's byte-prefix ingest (`LLAMA_SERVER_INGEST=1`) also needs, on a door we host:

- `X-Session-Id`, the session's id, on every request: the conversation its previous body is kept
  under. No secret goes in it.
- `Content-Length` and no chunked transfer: ureq sends a byte slice with its length.
- A body under 4 MiB. A larger one is sent as is and parsed whole by the server; the daemon says
  so once per door (`INGEST_MAX_BYTES`).
- Delta turns (`docs/delta-turns.md`) keep this order: their `previous_response_id` and
  `conversation_hash` are the last keys.

The tests also check that every field that moves between turns (thinking, the answer cap, a JSON
round) sits after `messages`, and that the request carries both headers.

## When the prefix legitimately changes

The server must treat these as a divergence and fall back to the last boundary that still matches:

- A compaction fold. The fold request is the live bytes plus the instruction; the conversation
  after it starts from the summary.
- A spill or eviction that rewrites an older tool result.
- The system prompt rebuilt, the late block (second head message) changed, or the tool list
  changed - an MCP server connecting, a mode change.
- A door rule learned from a refusal: `mid_system` flipped to user turns, thoughts required on
  every assistant, a picture or a model marked text-only.
- The picture budget: a new picture past the door's budget turns the oldest sent picture into
  its text description.
- Request-only rows: `TurnRequest::tail`, a filler result for a call that had not answered yet,
  and on a door that takes mid-history `system` (`MidSystem::Native`) a trailing system row sent
  as `user`, which is `system` again once a turn follows it.
