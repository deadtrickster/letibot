# `/remote-control`: LibreChat as a head of a letibot session

`/remote-control` exposes one session to an OpenAI-compatible endpoint served by
`letibot-mcp head-api`, so a LibreChat account can drive the session while a TUI head keeps
working on it. The session stays the session - its daemon, its record, its permissions and its
seat ownership do not move.

```text
  TUI head ──┐
             ├── unix socket ──▶ harnessd (one turn, one record, one gate)
  LibreChat ──POST /v1/chat/completions, Bearer <token>──▶ letibot-mcp head-api ──┘
```

## The toggle

In a session's head:

```text
/remote-control            toggle exposure
/remote-control on|off     set it
/remote-control status     report it
```

The flag is the session's own row (`session.remote_control`, schema v74), off by default. It is
persisted, so a daemon restart keeps the exposure; a child session has its own row and never
inherits its parent's. Only the operator's line reaches the verb. While the flag is on, the
session's settings row carries `remote_control: on` and the head draws `remote-control on` on its
status row.

## Run the server

```sh
# one <label> <token> per line, mode 0600; the label is the source the head is recorded under
printf 'alice %s\nphone %s\n' "$(openssl rand -hex 32)" "$(openssl rand -hex 32)" \
  > ~/.config/letibot/head-api.tokens
chmod 600 ~/.config/letibot/head-api.tokens

letibot-mcp head-api --listen 192.168.1.163:8792 --token-file ~/.config/letibot/head-api.tokens
```

`--listen ADDR:PORT` binds exactly the address given, and `--token-file PATH` is required. The
file must be a regular file only you may read (mode 0600). Each line is `<label> <token>`
(`label: token` is accepted too); blank lines and `#` comments are skipped, a malformed line is
refused with its line number, and a token is never printed. A request without an
`Authorization: Bearer <token>` header, or with an unknown token, is `401` before the route is
looked at. The label becomes the identity this request attaches under (`librechat:<label>`), so
the session's log says which LibreChat account spoke.

`scripts/letibot-head-api.service` is the systemd `--user` unit: copy it to
`~/.config/systemd/user/`, edit the address and the token path, then
`systemctl --user enable --now letibot-head-api.service`. The startup line names the address, the
store and the box - never a token.

## OpenAI surface

### `GET /v1/models`

Lists the exposed sessions of this box's daemons: rows with `remote_control` on whose daemon is
answering on its socket. Each entry is

```json
{
  "id": "<title-or-short-id>@<box>",
  "object": "model",
  "created": 1700000000,
  "owned_by": "letibot",
  "session_id": "s-..."
}
```

The id is the session's title once it has one, else its head short id (`…last8`), suffixed with
this box's short name. A client that fetched the list while a session was untitled keeps
resolving after the session is auto-titled: its id, its short id and its current display id all
name the session in `model`.

### `POST /v1/chat/completions`

`model` is one of the `/v1/models` ids. `messages` is LibreChat's history, and it is ignored
except for the **last `user` message**: the session keeps its own context on its daemon, so the
completion sends only that line as a `Prompt` frame (queued behind a running turn, exactly as
another head's line is). `stream: true` answers OpenAI SSE; absent or `false` answers one
`chat.completion` JSON.

Each chunk has one of:

- `delta.content` - the assistant's text, plus one compact markdown line per tool call and its
  short result, e.g. `> bash: cargo test -p x - ok, 412 passed`;
- `delta.reasoning_content` - the model's reasoning;
- a final `delta: {}` with `finish_reason: "stop"`, then `data: [DONE]`.

A disconnect never interrupts the turn: the streaming head notices the client is gone, sends
`Detach`, and the session finishes its turn on its own. A message that is exactly `/stop` sends
an `Interrupt` frame and the stream ends when the turn reports its end.

### Cards

A permission or question card raised during the turn is streamed as a markdown block with
numbered options and the stream ends; the turn stays parked on the card. The next completion to
that session answers it through the same frame a TUI head sends:

- a number (`1`, `2`, ...) or an exact label chooses an option; for a permission that sends
  `Answer`, for a question `AnswerQuestion`;
- any other text on a **question** is the head's `Reply…` row (R616): the words go back as the
  person's own answer, with no option index.

A permission card shows `allow_always` with the note that it is only answerable from a TUI head.
This server never sends `Answer` for it: the message is answered with that refusal and the card
stays open for a TUI head or another option here.

## The record

A completion is an ephemeral head attached over the head protocol (`Attach`, `Prompt`,
`Answer`/`AnswerQuestion`, `Interrupt`, `Ack`, `Detach`; events read back include `Delta`,
`ToolCallProposed`, `ToolFinished`, `TranscriptAppended`, `DecisionRequested`, `TurnFinished`,
`TurnEnded`, `TurnInterrupted`, `TurnFailed`). Its prompt is a normal operator row, exactly the
last user message as typed, attributed to the operator with the head recorded as
`librechat:<label>`: one message, one record row, no operator-only side rows.

## LibreChat

`librechat.yaml`, custom endpoint (the key is entered per LibreChat account - that is the account
association):

```yaml
endpoint:
  custom:
    - name: "letibot"
      apiKey: "user_provided"
      baseURL: "http://192.168.1.163:8792/v1"
      models:
        # LibreChat's schema wants one entry; `fetch` fills the picker from GET /v1/models.
        default: ["letibot"]
        fetch: true
      titleConvo: false
      summarize: false
      streaming: true
      modelDisplayLabel: "letibot"
```

`apiKey: "user_provided"` asks each account for its token from `head-api.tokens`; the server
never sees the account, only the token's label. `models.fetch: true` is what turns the model
picker into the exposed-session picker: each `GET /v1/models` entry is one session with
`/remote-control on`. `titleConvo: false` and `summarize: false` keep LibreChat from making its
own model calls against `/v1/chat/completions`; the session's title and history stay the
session's. In the letibot LibreChat fork a card block also draws its numbered options as buttons
under the message; a click sends the option's number as the next message, and `allow_always` is
disabled there too.

## Tests

- `crates/bridge/tests/head_api.rs`: wrong/missing token 401; `/v1/models` lists only
  `/remote-control on` sessions; a completion sends only the last user message and streams
  text/reasoning/tool lines in order then `[DONE]`; a disconnect leaves the turn running;
  `/stop` interrupts; a card streams numbered options and the next message answers it (a choice
  and the `Reply…` free row); `allow_always` is shown but not answerable from the API; the
  `/remote-control` toggle survives a daemon restart.
- `crates/bridge/src/head_api.rs` unit tests: token-file parsing and auth, card moves and the
  `Reply…` row, `allow_always` refusal.
- `crates/tui/src/app/tests/statusrow.rs`: `remote_control_on_draws_a_mark_on_the_status_row`.
- `crates/tokencore/src/store/tests.rs`: the flag's row and its default off.
