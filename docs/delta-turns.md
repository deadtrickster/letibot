# Delta turns (client side)

On a door we host, a session's own turn can send only the messages since the previous response,
with that response's id, and the server prefills only the tail from the state it kept. The server
contract is `docs/delta-turns.md` on the llama.cpp fork (branch `ik/delta-turns`, 4136e8afbd); this is
letibot's side of it. Off by default.

## Turning it on

`delta_turns = true` in a `[provider.<name>]` entry that also says `hosting = "self"`. Only
chat-completions doors, and only the session's own door (`class = agent`): warm-ups, rolling
chunk calls, guards and judges never continue the chain, because their requests would replace the
conversation's link. The key is read like every other key; a daemon too old to know it ignores it.

Even with the key set, a delta goes only while the server's `GET /props` says
`"delta_turns": {"enabled": true}`. The answer is cached per server for 10 s, dropped on a miss,
and replaced by a 10 min "no" when a server answers a delta without taking it (below).

## The wire

All names are in `crates/provider/src/delta_turns.rs`.

- Request: the same byte-stable body as a full turn (`docs/byte-stable-bodies.md`), with
  `messages` cut to those after the previous request's messages (the stored assistant reply
  first), plus `previous_response_id` and `conversation_hash` after the list.
- `conversation_hash`: sha256 hex of the previous request's bytes as SENT - full or delta - from
  byte 0 through the closing `}` of its last message.
- Response: `delta_state` on the `finish_reason` chunk carries `response_id` (the next turn's
  `previous_response_id`) and, when the server kept no record, a `reason` saying why - and a
  `reason` beside an id still says NO record was kept: darwin at a media seam names the
  response's own id with `tier: "gone"` and `reason: "media_at_the_seam"` and stores nothing
  under it. Also `tier`, `age_s`, `hit`, `prefilled`, `reused`. A server in delta mode sends
  `x-llama-delta-hit` on every 200: where it found the previous state, or `full`.
- Miss: `409 {"error":{"code":"resend_full","type":"delta_miss","reason":...,"message":...}}`.
  Refusals read off the body (`unknown_id`, `hash_mismatch`, `media`, `template_unsafe`,
  `disabled`) are always that 409. Those that need a render or a cache probe (`params_changed`,
  `prefix_changed`, `render_error`, `verify_mismatch`, `gone`) come after admission: when the
  request waited in the queue, its 200 and `: queued` comments are already out, and the same error
  with `"status":409` is the stream's one event. An older server sends any miss that way, without
  `status`. Acted on by `code` only; the reason goes to the metrics row.

## The chain

One file per session, `<session logs>/delta-chain.json`, so a daemon restart can still try a
delta. It holds the door, model and URL, the response id, the contract hash, our own hash of the
full body's prefix with its message count, the prompt-shaping fields after `messages`
(`chat_template_kwargs`, reasoning settings, `tool_choice`, `response_format`), and the last
reported tier and age. It is rewritten after every answered turn and deleted when a fold or a
rolling swap lands (`fork_onto`, which `/compact` also takes) and replaced by a fold mark.

A delta is sent only when all of these hold, else the turn goes full and the row says why:

| why not | |
|---|---|
| `no_state` | no chain: the first turn |
| `full_after_swap` | the first send after a fold, a rolling swap or `/compact`: expected, not a miss, says nothing to a head |
| `other_door` | the chain is another door's, model's or URL's |
| `unconfirmed` | the previous response carried no `delta_state` |
| `no_record` | its `delta_state` said no record was kept: `response_id` null, or a `reason` (`media_at_the_seam`, `not_text_only`) beside the id - and the empty id is kept in the chain, so every later turn goes full without the 409 a delta for that id would eat |
| `prefix_changed` | the full body no longer starts with the history the link stood for (fold, spill, system prompt, tools, a door rule learned from a refusal) |
| `params_changed` | a prompt-shaping field after `messages` changed; the server would answer `params_changed` |
| `no_tail` | nothing new since the previous request |
| `media` | the new messages hold an image or a file; the server refuses media in a delta tail, and `/props` does not say otherwise |
| `not_enabled` | `/props` does not enable it, or the server is distrusted |
| `unsplittable` | the body could not be cut at its message boundaries |

## Failure modes

- `resend_full`, for any reason and in either form: the full body goes once in the same turn,
  never a second delta; `/props` is asked again on the next turn.
- A miss that says the server holds nothing usable for the id named (`unknown_id`, `gone`,
  `params_changed`, `hash_mismatch`, or a 200 that took the delta as a whole conversation) drops
  the chain before that full body goes, whatever kind of turn this is: a full send cut mid-answer
  by a restarting box would otherwise leave the dead id there to be tried again as a delta, and the
  same delta fails the same way twice. A reason about the request (`media`, `template_unsafe`,
  `disabled`), or one about our history no longer matching the record's (`prefix_changed`), keeps
  the chain.
- 200 to a delta without `x-llama-delta-hit`, or with `full`: a server that ignored
  `previous_response_id` and is answering
  the tail as the whole conversation. The stream is dropped unread, the full body goes once, and
  the server gets no delta for 10 min.
- Any other error is handled as for a full request; the chain is kept.
- A response with no `id`: the chain is deleted.

## What it costs and says

Every turn on a delta door writes a `delta.turn` metrics row: outcome, bytes sent, full body
bytes, bytes saved, plus `hit`, `tier`, `age_s`, `prefilled`, `reused`, the miss's
`miss_reason` and a null record's reason from the server. A turn
that re-prefilled a conversation the client expected the server to hold (`resend_full`,
`not_honoured`, `prefix_changed`, `params_changed`) also files `model_full_reprefill`, a routine
warning heads already draw. No protocol change.

## The shadow lineage (rolling compaction)

With rolling compaction on, a second chain, `<session logs>/delta-chain-shadow.json`, holds the
compacted conversation's frozen segments (the server's "Shadow lineage"). Each pause after a chunk
record is written sends an extension on it: the session's prompt and the segments, `max_tokens: 0`,
`add_generation_prompt: false`, at batch priority, as a delta on the shadow's last id. A live turn
cancels an extension in flight; the server keeps an id only once its final chunk is sent, so the
next extension continues from the last complete one. The client never sends a prefill-only request
that ends on an assistant message.

A miss on the shadow drops it, with no resend. At the swap the live chain takes the shadow's link,
and the next turn is a delta on the shadow's id carrying the facts item, the raw tail and its own
message. The swap itself sends nothing, and the live chain it writes replaces the fold mark, so
that turn is a delta, not `full_after_swap`. Off unless rolling compaction is on for the door
(`[rolling_compaction]` in the user's `leticode.toml`, or `LETIBOT_ROLLING_COMPACTION=1`) and the door
has `delta_turns`. The `swap` row says what happened (`shadow`), with
`tail_tokens` (the first round's uncached prompt), `shadow_lag_tokens` and `swap_ttft_ms`.

## Not covered yet

- `GET /v1/delta/{id}` to price the next turn before sending it, and compaction or pre-warm in a
  pause from the reported tier.
- The responses protocol (`responses.rs`).
- A router in front of several replicas answers `/props` for one of them; a delta that lands on
  another replica misses and costs one extra request.
