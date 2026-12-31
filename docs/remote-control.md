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
file must be a regular file only you may read (mode 0600). Each line is `<label> <token>`, with an
optional `YYYY-MM-DD` date third (`/login chat` writes it); blank lines and `#` comments are
skipped, a malformed line is refused with its line number, and a token is never printed. A request
without an `Authorization: Bearer <token>` header, or with an unknown token, is `401` before the
route is looked at. The label becomes the identity this request attaches under
(`librechat:<label>`), so the session's log says which LibreChat account spoke. The server re-reads
the file whenever it changes on disk - no restart - so a line `/login chat` adds is accepted at
once and a line `/logout chat` removes stops working at once; a malformed edit keeps the last good
list. An empty file starts the server with no tokens at all (`/login chat` can link the first).

On start the server writes `head-api.json` (mode 0600) into the letibot data directory
(`~/.local/share/letibot/head-api.json`, `--state-file PATH` moves it): its listen address, the
token file and the operator secret the local `/login chat` and `/logout chat` verbs present to the
operator routes. The secret is never printed.

### Pairing a LibreChat account (`/login chat`)

Instead of copying a token out of `head-api.tokens` into LibreChat, a LibreChat account can link
itself with a short device code:

1. LibreChat (an endpoint marked `letibotPairing: true`) calls `POST /v1/pair/start` with
   `{client: "librechat", account_hint}` and shows the `code` (`K7Q-4FX`, no `0`/`O`/`1`/`I`/`L`).
   The start route needs no bearer and is rate-limited per address (six a minute, sixteen waiting
   pairs at once); the code lives 300 s and is single-use.
2. The operator types `/login chat K7Q-4FX` in a letibot head. The head asks first - a link can
   drive every session exposed with `/remote-control` - and on `y`/enter the daemon asks the head
   API to look the code up and approve it. The server mints a random token and appends
   `<label> <token> <YYYY-MM-DD>` to the token file (0600) with label `librechat:<account_hint>`
   (or `librechat:<code>` when the client gave no hint). `n` declines the code so LibreChat hears
   `denied` at once; Esc puts the card away and links nothing.
3. LibreChat polls `POST /v1/pair/poll {device_secret}` (every `interval` s) and gets
   `{"state":"pending"}`, then `{state:"approved", token, label}` exactly once, or
   `{state:"expired"}` / `{state:"denied"}`. A second poll after approval is `denied`.

`/login chat` with no code lists the linked labels with their dates; `/logout chat LABEL` removes
that label's line and the head API refuses its token on the next request. `POST /v1/pair/cancel
{device_secret}` lets a client stop waiting (the code becomes `denied`). The operator routes
(`POST /v1/operator/pair/lookup`, `/approve`, `/deny`, `GET /v1/operator/links`, `POST
/v1/operator/revoke`) require `Authorization: Bearer <operator_secret from head-api.json>`; codes
and tokens are never written to a log line.

A paired line carries no `owner` marker, so it reaches no session until the operator shares one:
append `sessions=<session id or model name>,...` (or `sessions=*`) to its line in the token file.
The file is re-read on the next request. Such a line lists, chats with, follows and stops only those
sessions, may answer their cards once or refuse them, and is pushed only their cards.

### One head-api for several boxes (the hub)

With `~/.config/letibot/head-api-boxes.toml` present, head-api is the fleet's hub
(`design/p27-fleet-head-api.md`):

```toml
[box.arangodb1]
url = "http://127.0.0.1:18801"          # the box's loopback head-api, through an ssh -L
token_file = "~/.config/letibot/hub-links/arangodb1.token"   # 0600, re-read per request
```

`GET /v1/models` and `GET /v1/sessions` fan out to every box within 1.5 s and merge, each row with
an additive `box`. A request naming one session goes to its box unchanged, SSE included: the
completion, `/v1/cards` and both card answers by `model`, everything under `/v1/sessions/{model}/`
by path. The box is the `@box` suffix of the model id, else the box whose list held that id. A box
that does not answer keeps its last list with `state: "stopped"` and `reachable: false`, and a
request to it is `503 box_unreachable`, never retried. The link token is the box's own pairing
(`/login chat` there) and needs the `owner` marker for the session routes. Only an owner token makes
the hub ask the other boxes: a non-owner's `GET /v1/models` lists this box only, and of its session
requests only the Stop button (`POST /v1/sessions/{model}/interrupt`) is proxied, to a box named by
the `@box` suffix or already in the hub's index.

### Waiting cards reach LibreChat

A card raised while no LibreChat completion request is attached (an autonomous turn, or a phone
that dropped the stream) would otherwise stay invisible until the user sends another message.
With `--notify-url URL --notify-token-file PATH` (both flags, the secret file mode 0600) head-api
keeps one watch head on every exposed session and posts a notification to LibreChat:

```sh
printf '%s\n' "$(openssl rand -hex 32)" > ~/.config/letibot/head-api-notify.token
chmod 600 ~/.config/letibot/head-api-notify.token
letibot-mcp head-api --listen 192.168.1.163:8792 --token-file ~/.config/letibot/head-api.tokens \
  --notify-url http://192.168.1.163:3080/api/letibot/notify \
  --notify-token-file ~/.config/letibot/head-api-notify.token
```

- The watch is a deciding head that never answers one, so a permission or question raised with
  nobody else attached is still posed and waits for its answer (the completion request that
  answers it re-attaches as before).
- With a completion request attached, that request's stream already carries the card: no POST.
- Each decision is announced once. The POST is sent with `Authorization: Bearer <secret>` and
  retried with backoff on a transport failure or a 5xx; a 4xx is not retried. The secret is never
  printed (not in the startup line, not in an error).
- The body is `{type: "card", label, session_id, model_id, title, decision_id, markdown, aliases}`:
  `label` is the token label that last drove the session (which LibreChat account), `model_id` is
  the current `/v1/models` id, `markdown` is exactly the card block a completion would stream,
  and `aliases` are the model ids the session has been named by (auto-title changes the id).
- When the card is answered at another head (a TUI), head-api posts `{type: "resolved", label,
  session_id, model_id, title, decision_id, note, aliases}` with `note: "answered in a terminal
  head"` (or `"this card is no longer open"` for a timeout or a cancel). An answer from the very
  LibreChat account the card was announced to sends no resolved notice.

Head-api startup prints the notify URL and the secret file's path, never its contents. The watch
runs only when notifications are configured; with no flags no extra head is attached.

`scripts/letibot-head-api.service` is the systemd `--user` unit: copy it to
`~/.config/systemd/user/`, edit the address and the token path, then
`systemctl --user enable --now letibot-head-api.service`. The startup line names the address, the
store, the box, the protocol version and the oldest client it still answers - never a token.

## OpenAI surface

### What the box says about itself, without a token

Three routes answer before the bearer is read, because a client that has no token yet is the reader
they are written for:

| route | answers |
|---|---|
| `GET /v1/info` | `{"protocol":"1","oldest_client":"1","build":"v0.7.2+<sha>","box":"lab1x2","fences":{…},"routes":["chat.completions",…],"scopes_supported":[],"auth":{"bearer":"opaque","authorization_servers":["http://<the address you asked>"]}}` |
| `GET /.well-known/oauth-protected-resource` | RFC 9728 metadata: this box as the resource and as the authorization server, `bearer_methods_supported: ["header"]`, no scopes yet |
| `GET /.well-known/oauth-authorization-server` | RFC 8414 metadata: this box as the issuer, and a `note` saying the token comes from `/v1/pair/start` or the token file. No `/authorize`, `/token` or `/revoke` is named: they do not exist yet |

Every answer, including an error, carries `X-Letibot-Protocol: 1` and
`X-Letibot-Build: v0.7.2+<sha>`, so a bug report says what the server was without a second round
trip. A `401` also carries `WWW-Authenticate: Bearer resource_metadata="http://<host>/.well-known/
oauth-protected-resource"`, which is how an OAuth-shaped client finds the documents above; its body
is the one it has always answered with.

### `GET /v1/models`

Lists the sessions of this box a chat may speak to: every session with `remote_control` on that is
not archived - whether or not a daemon is standing behind it. Each entry is

```json
{
  "id": "<title-or-short-id>@<box>",
  "object": "model",
  "created": 1700000000,
  "owned_by": "letibot",
  "session_id": "s-...",
  "state": "running",
  "project": "letibot"
}
```

The id is the session's title once it has one, else its head short id (`…last8`), suffixed with
this box's short name. A client that fetched the list while a session was untitled keeps
resolving after the session is auto-titled: its id, its short id and its current display id all
name the session in `model`.

`project` (additive, as `GET /v1/sessions` spells it) is the project the session is in: the name
of the `~/.config/letibot/projects.toml` row whose folder holds its workspace, else the folder's
own label as an auto-project, else `null` when the row names no folder. A client that does not
read the key lists the model exactly as it always did.

`state` is `running` when a daemon is answering for the session and `stopped` when the
session is on disk only. The key is additive: a client that does not read it lists the model
exactly as it always did. It is what lets a conversation outlive a reboot - a client that checks
the model id a chat stored against this list would otherwise refuse the whole conversation, where
the truth is that the session is asleep and the next message wakes it. An archived session is on
no list at all.

A row whose daemon still runs an older build (its `Hello` names a protocol below this server's)
also carries `"stale": true`, `daemon_protocol` and a `stale_note` sentence; so does that
session's `/status`. The daemon re-executes onto the installed build at its next idle moment
(`[daemon] reexec_on_update`, `docs/config/leticode.toml.md`). A path segment naming a session
may encode the `@` as `%40`.

After the sessions come the Claude Code models of a box that has `claude`, one row each, with
`"engine": "claude-code"`, a `label` (`Claude Code · opus5.5`), `facts`, `created: 0` and no
`session_id`. Such an id (`claude/opus5.5`) is what `POST /v1/sessions` takes as `model` to start a
session. It is not one a completion can speak to, so a client keeps rows without a `session_id` out of
its list of conversations.

### `POST /v1/chat/completions`

`model` is one of the `/v1/models` ids. `messages` is LibreChat's history, and it is ignored
except for the **last `user` message**: the session keeps its own context on its daemon, so the
completion sends only that line as a `Prompt` frame, on the lane the body names (see **Delivery
lanes** below; with no `delivery` field it waits behind a running turn that has begun to answer). `stream: true` answers OpenAI SSE; absent or `false` answers one `chat.completion` JSON.

Each chunk has one of:

- `delta.content` - the assistant's text, plus one compact markdown line per tool call and its
  short result, e.g. `> bash: cargo test -p x - ok, 412 passed`, and the tool fence below it;
- `delta.reasoning_content` - the model's reasoning;
- a final `delta: {}` with `finish_reason: "stop"`, then `data: [DONE]`.

Beside the chunks, the record's other rows ride the stream as `event: row` SSE events in the item
shape `GET …/history` returns (see **Rows beside the chunks** below). A client that knows no `row`
event ignores it.

#### The files a turn changed

A tool call that changed a file carries the change on its `letibot-tool` fence, so a client draws a
diff card instead of a line of prose. The block's JSON gains `edits` besides the keys
[The tool fence](#the-tool-fence) lists; the key is absent when the call changed no file.

```json
{"path": "src/lib.rs", "created": false, "added": 2, "removed": 1, "truncated": false,
 "hunks": [{"old_start": 41, "old_lines": 5, "new_start": 41, "new_lines": 6,
            "lines": [{"op": "context", "old": 41, "new": 41, "text": "let x = 1;"},
                      {"op": "del", "old": 42, "new": null, "text": "let x = 0;"},
                      {"op": "add", "old": null, "new": 42, "text": "let x = 2;"}]}]}
```

- `op` is `context`, `add` or `del`. `old` and `new` are the 1-based file lines the text sits at on
  each side - `null` on the side with no line there, which is what an addition and a deletion are -
  so a card has the gutter the TUI prints. A hunk's `old_start` / `new_start` are that same
  numbering, and `0` means the side has no lines at all: a created file reads `-0,0 +1,N`, the way
  `diff -u /dev/null f` does.
- `added` and `removed` are the whole change's, counted off the edit script before anything is cut.
  `truncated` says the hunks are not the whole change - because a bound here dropped them, or
  because the tool's own excerpt of the file was cut and the row carries no more than that. A file
  whose hunks were dropped is still listed, still with its counts: which forty files changed is a
  fact even when only eight diffs fit.
- `note` is present when the call did not apply and the two sides are what it proposed (a refused
  edit); a card says so above the diff rather than drawing it as a change.
- Three lines of context per hunk, from the same `rano::diff` call and window the TUI's edit card
  re-diffs its excerpt with, so the two heads break at the same lines and number them the same.
  The bounds are size, not meaning: 8 files of one call carry hunks, 120 lines per file, 400
  characters per line (a cut line ends with `…`), 20 000 characters of line text per fence. The
  lines are the transcript's own sanitised text - terminal instructions taken out - before the two
  sides are compared, so what is drawn is what the card's text says.

A turn that changed files ends with one `letibot-files` fence, after its last text and before the
`stop` chunk:

```json
{"version": 1, "files": [{"path": "src/lib.rs", "added": 2, "removed": 1, "created": false}]}
```

Each file once, in the order the turn first changed it, with the counts the cards showed - a file two
calls touched has the two changes added up - and `created` true if any call made it. A turn that
changed nothing writes no fence: an empty card is not a fact. An interrupted turn's summary is
written too, because what a stopped turn did change is exactly what its reader wants to know. A
follow-on completion (`letibot.follow`) streams the turn from the moment it attaches, so a turn
whose edits happened before that moment has nothing to summarise.

Both fences carry the same `<!-- letibot:fallback:start -->` markdown as every other block, so a
client that parses no JSON still reads `> edit: src/lib.rs - ok, …` and
``Files changed: `src/lib.rs` (+2 -1)``.

A disconnect never interrupts the turn: the streaming head notices the client is gone, sends
`Detach`, and the session finishes its turn on its own. A message that is exactly `/stop` sends
an `Interrupt` frame and the stream ends when the turn reports its end.

A completion stream follows a turn for at most 30 minutes (`TURN_PATIENCE`). When the deadline
passes with the turn still running, the stream does NOT end with a 502 an empty chat bubble hides
and a client retries: it ends as a normal completion, with one `letibot-notice` fence in its text,
`finish_reason: "stop"` and `data: [DONE]`. The notice is `info`, code `turn_continues`, and
carries an additive `follow` object naming the route a chat calls to pick the rest of the running
turn up:

````markdown
```letibot-notice
{"version":1,"level":"info","code":"turn_continues","text":"the session is still working; the rest of this turn arrives in the chat","model":"","since_ms":1800000,"follow":{"method":"POST","path":"/v1/chat/completions","body":{"stream":true,"letibot":{"follow":true}}}}
```
````

`since_ms` is the deadline that passed. The head only detached: the session keeps the turn and
does not interrupt it. What a client must call to see the rest is a follow-on completion -
`POST /v1/chat/completions` with the **same `model`** the timed-out completion addressed, plus the
`follow.body` keys (`"stream": true`, `"letibot": {"follow": true}`); no `messages` are needed.
That is the same follow-on route a card's `follow: true` opens, and it streams the rest of the
turn from the moment it attaches, ending at turn end (or at the next own card) with `stop` and
`[DONE]`. A follow-on that arrives after the turn already ended answers at once with one empty
`delta.content` and `stop`. The `follow` key is additive: every notice that is not this one omits
it, and a client that does not know it still sees a json code block.

A provider trouble that arrives while the stream is open - a waiting door, a limit line, a retry
row, a note beside the conversation - rides it as one fenced block of its own, on a line of its
own, and never ends the stream:

````markdown
```letibot-notice
{"version":1,"level":"warn","code":"self_door_waiting","text":"the model server for local/qwen at 127.0.0.1:8080 is not answering; waiting for it to come back","model":"local/qwen","since_ms":12,"id":"self_door_waiting@1797947424000"}
```
````

The lines a chat is told about are the TUI's, read off the one model both heads draw from
(`letibot_sessionlog::notice`): the waiting row, the limit line and the retry row stand and lift
on the same events, in the same order, on a screen and in a chat. `level` is `warn` for a line that
stands, `info` for a line that comes down (a door that answers again, an endpoint that answers
again), and `error` for a note the log files as a failure - a spent account, a refused connection.
`code` is the warning's own code, or `model_retry` for the retry row; `model` is the model the line
is about, empty when the event names none; `id` (additive, `code@ts`) is the notice's own identity
- the same event keeps it across polls, a new event gets a new one, and a client dismisses the
notice by it (see the status route below). A client that does not know the fence still sees a json
code block. The notice is said to the person reading the chat: it is never sent to the model, and
the turn carries on underneath it.

A **standing line** is what the status route answers with until it comes down: `self_door_waiting`
while a self-hosted door is waited out, the limit line (`limit_park`, `model_fallback`,
`limit_resumed`, `limit_returned` - the newest one, closed by a turn that ends after it), and
`model_retry` while the ladder is trying an endpoint. A **note** is said once and forgotten: it
neither raises a chip nor takes a standing line down. The notes are the ones the TUI files beside
the conversation - `endpoint_refused`, `model_endpoint_retry`, `provider_quota`, `provider_back`,
`model_fallback_skip`, `provider_refusal_body` and the rest of the ladder's diagnostics. The
ladder's `rate_limit`, `timeout` and `stall` are the retry row's to say and are not notices of
their own.

A provider trouble is lifted as soon as the provider answers a request or a health probe again -
in this session or in another session on the same door - with `info`, code `provider_answered`: the
standing line names a trouble that is over, and a chip must not keep saying it.

A self-hosted provider (`hosting = "self"`) that is down - a refused or cut connection, a `502` or
`503`, or silence while its health check fails - is waited out by the turn for up to
`[provider] restart_budget` (30 minutes unless `leticode.toml` says otherwise), and the wait is said
once as `warn`, code `self_door_waiting`. Its health is probed at a growing gap, and the prompt is
sent again as soon as the door answers, which lifts the line with `info`, code `self_door_back`.
What a cut answer had streamed is discarded. When the window runs out the turn is parked, not
failed: it ends with `TurnInterrupted`, and `self_door_down` says why. The session probes the door
every ten seconds, across a daemon restart too, and takes the turn up again by itself; a prompt sent
meanwhile waits with it. An older daemon filed `provider_back` instead, a note whose additive
`action` object names the tap that resumes the turn.

`action` is additive at the same fence version: every notice that is not a recovery offer omits it.
`path` is the verb route for the session the notice is about and `body` is the line that route
takes; `/retry` asks the failed turn's last request again as it stood. Cloud providers keep the
fail-fast rule: the restart wait is only for a door this box hosts.

#### A stopped session wakes for the message

When `model` names a session the store holds with `/remote-control` on but no daemon is answering
for, an **owner's** message wakes it and is then sent as any other message is. The wake is the
same call `POST /v1/sessions/{id}/wake` makes, in the session's own folder, and it names no model:
the model, its endpoint, the dialect and the point the conversation stands at are the session row's
own and the daemon restores them as it opens. The stream then opens with one notice of its own
before the answer, and carries on as any completion does:

````markdown
```letibot-notice
{"version":1,"level":"info","code":"session_woken","text":"this session was stopped; it was woken to answer this message, which is the first thing it has answered since","model":"","since_ms":4200}
```
````

That fence is the stream's first paragraph, at the same version as every other notice; the wake is
said to the person reading the chat and is not held as the session's standing notice. The wait is
`since_ms` - how long the resume took - rather than a number inside the sentence, which is what
keeps the sentence something a client can replay. A token that is not the owner's gets
`404 {"error":{"code":"session_stopped"}}` and starts nothing. A wake whose daemon answers but has
not finished the resume is `503 session_waking` - send it again in a moment, nothing was sent - and
one whose daemon cannot come up at all is `502 wake_failed` with the reason.
The bound a wake waits on is 180 s, the resume's own rather than a head's patience: a long
conversation is a minute of replay, and a shorter bound answers "the session did not wake" for a
session that is still coming up. Waking also restarts the session's own TTL clock,
which is what a deliberate reopen means: a session brought back is not closed a minute later by a
bound that kept running while its daemon was down.

#### Delivery lanes

A body may name the lane its prompt travels on: `"delivery": "steer"` or `"delivery": "queue"`.
An absent field - and `null` - is `queue`, except while the running round has produced nothing yet:
there it is `steer`, so the line is asked at once instead of waiting behind an answer. The two
lanes mean different things, so a word outside them is refused by name: `400` with code
`unknown_delivery`, nothing sent. `delivery` belongs to a prompt: on a follow completion, which
sends none, it is `400` `delivery_needs_prompt`.

- `queue` (the default) waits behind the running turn and runs as a turn of its own, exactly as
  any head's line has always waited. The completion streams that own turn from its start.
- `steer` joins the turn already running: its text reaches that turn at its next step boundary -
  between a tool result and the next model call - and no new turn opens. Before the round's first
  output the request in flight is cut and asked again with both lines. The steer's completion
  streams along until that turn ends.
- With no turn running the two lanes are the same act: the prompt opens its own turn, and the
  stream says nothing about the lane. There was nothing to join.

A steer that joined a turn says so as the FIRST paragraph of its own stream, one fenced block:

```json
{"version": 1, "delivery": "steer", "turn_id": "t-…"}
```

`turn_id` names the turn it joined - the same id `…/status` answers while that turn runs. A client
that does not know the tag sees a json code block and ignores it, as it ignores the notice
fences. The block belongs to the steer's stream only: the turn's own stream does not carry it, and
an idle-session steer writes none.

`"letibot": {"follow": true}` in a `stream: true` body makes the completion a follow-on: it sends
no prompt (`messages` is ignored), attaches to the addressed session, and streams the turn already
running from that moment on - text, reasoning, tool lines, ending at the next own card as above -
with `finish_reason: "stop"` and `[DONE]` at turn end. On an idle session it answers at once with
one empty `delta.content` and `stop`. A follow-on with `stream` false is `400` with code
`follow_needs_stream`. `POST /v1/cards/answer` answers `{"answered": true, "follow": true}` when
the answered card was this session's own and its turn is still running, telling the client to open
a follow-on completion; `follow` is `false` otherwise.

#### Rows beside the chunks

The stream's text draws the assistant's words, the tool fences and the cards. The record's other
rows - what the daemon handed the turn and what another head said into it - ride the same stream
as their own SSE event, so a chat shows them live instead of only after a reload:

```text
event: row
data: {"seq":12,"role":"notice","text":"#41 [host] from cc@rano (session) to all, passing by\n> gate is green","ts":1700000000000,"turn_id":"s-…#t0#3","of":"room","messages":[{"room":"host","from":"cc@rano","seq":41,"text":"gate is green"}]}

```

`row` is an additive event kind beside the default `message` chunks: a client that knows none
ignores it, and no fence version or protocol number moves. Its `data` is one item exactly as
`GET /v1/sessions/{model}/history` spells it - `seq`, `role`, `text`, `ts`, `turn_id`, plus a
notice's `of` and `messages`, plus `wake: true` on the row that opened a wake turn (see `turn_id`
under the history route) - so a live row and the history row of the same transcript row are the
same item. `role` is `user` or `notice`:

- `notice` - a room message, a `[monitor]` note, a `[meanwhile]` digest, another session's words:
  every row history replays with `of`, and `messages` or `offer` when it carries one;
- `user` - a prompt another head sent into the running turn (a steering line from a terminal head,
  say), the row the model was sent, with no `of`.

The prompt this completion itself sent is the chat's own message and is not repeated as a row; a
follow-on completion sends none, so every `user` row it carries is another head's. Assistant text,
reasoning, tool rows and cards stay the stream's own content and are never repeated as rows.

### `POST /v1/sessions/{model}/interrupt`

The Stop button. `{model}` is what a chat addresses - the `<title>@<box>` id, percent-encoded or
not, or the session id - and every token that may chat with the session may call it; it is not an
owner's alone. With a turn running it sends the same `Interrupt` frame a `/stop` message does and
waits, as long as 60 s, for the turn to report its end: `202 {"interrupting":true,"turn_id":"…"}`.
With nothing running it is `200 {"interrupting":false}`, a model no exposed session answers to
is `404`, and a daemon that refuses the frame is `409 {"error":{"code":"refused",...}}`. A
completion stream following the interrupted turn ends with one last `delta.content` of
`\n\n_Stopped._`, then `finish_reason: "stop"` and `data: [DONE]`. Aborting the HTTP stream is
still only a detach - the turn carries on - so a client's Stop button has to call this route.

### `POST /v1/sessions`: start a session from the chat

An owner-only route (a token line marked `owner`) that opens a NEW session for the chat, the way
`leticode_start` opens one - the same start path, not a second one: the placement, the folder's
daemon, the session, its model, its approval point and the first prompt.

```json
{
  "folder": "<one of GET /v1/folders>",
  "host": "<one of GET /v1/hosts>",
  "model": "<provider/model>",
  "mode": "read-only",
  "prompt": "the first turn"
}
```

`folder` is one `GET /v1/folders` lists, a path a project in `~/.config/letibot/projects.toml`
names for that host (`GET /v1/projects`'s `boxes[].path`), or any other folder: absolute or `~/`,
asked of that box as `POST /v1/folders/check` asks it, and started in as the box resolves it. One
that is not a directory there is `400 unknown_folder`, a relative path `400 invalid_request`.
`host` is one `GET /v1/hosts` lists, or this box's own name, which is `local`; anything else is
`400 unknown_host`, and nothing is started.

`"project": "<name>"` stands in for `folder` (both is `400 invalid_request`): the registered
project's folder on `host`, and `host` may be left out for the project's first candidate box. The
project's `model` and `mode` apply when the body names none. `400 unknown_project` for a name the
registry does not hold, `400 no_folder_on_host` for a box the project has no folder on. `model`, `mode` and `prompt`
are optional: `mode` defaults to `writes-allowed`, the point `leticode_start` opens at; `prompt`,
when given, is sent as the session's first turn exactly as a completion sends one - the
operator's own row, recorded under `librechat:<label>` - and without it the session opens idle.
The session is the operator's own: a root of origin `operator`, never a seat's package, and no
head is held once the request ends. `/remote-control` is turned on, so `/v1/models` lists it at
once.

`"engine": "claude"` starts the session on Claude Code (`claude -p`, owned by the session's
daemon, its tools on that daemon's box, so a `host` other than `local` is refused): `model` beside
it is then Claude Code's own `--model`, and `"claude_session": "<uuid>"`
resumes that Claude Code session under its own id instead of a fresh one. An engine word other than
`letibot` or `claude` is `400 unknown_engine`, and a `claude_session` that is not a uuid, or given
without the engine, is `400 invalid_request`. `"max_turns": N` (a whole number, at
least 1) is the chat's own turn cap, as `/models claude max_turns=N` sets it, and is `400
invalid_request` without the engine. The keys are additive; a body without them starts the session as
before.

`"package": "<name>"` starts the session as a package, in a worktree of its own rather than in the
folder:

```json
{
  "package": "fix-login",
  "folder": "/home/me/Projects/app",
  "brief": "what to do",
  "model": "<provider/model>",
  "mode": "writes-allowed"
}
```

The worktree is under the gc directory, on branch `pk/<id>/<name>` cut from the repository's queue
target, as `leticode_start` cuts one. `brief` is required and is the first turn; `prompt` beside it,
or `brief` without `package`, is `400 invalid_request`. `project` may stand in for `folder`. `host`
may be left out and is then `local`. `model` and `mode` default to the row of the project that holds
the folder. A row's `allow-all` is not taken for a package: `400 mode_not_asked` until the body names
a `mode`. A folder in no repository on this box is `400 not_a_repository`. The `201` row carries five
more keys: `package` (the name as the branch spells it), `worktree`, `branch`, `base_sha` and
`base_from`. The session is still the operator's own, so it is in the panel and nothing closes it for
idleness.

`201` answers the row `GET /v1/sessions` spells for it, live: `{id, title, model_id, llm,
workspace, host, state, live, remote_control, last_activity_ms, open_cards, held, project}` (`held` is
`null`: its own daemon holds it), `model_id` being
what a completion addresses it by. A start the chain refuses is `502 {"error":{"code":
"start_failed","message":<the start's own sentence>}}`: a mode or model name this box cannot
answer to, a host whose daemon already holds the folder on another machine, or `allow-all`, which
needs a person's yes in a head and is refused by the daemon in its own words (the session it had
opened stays at the daemon's own point, unexposed, and nothing ran). A valid token not marked
`owner` is `403 not_owner`.

### `GET /v1/sessions`: the operator's sessions panel

Owner-only. This is the remote-control panel, so it lists the conversations a remote operator can
act on: the **top-level** sessions with `/remote-control` on, live or stopped, each row `{id, title,
model_id, llm, workspace, host, state, live, remote_control, last_activity_ms, open_cards, held}`.
`state` is `asking` only while one of the session's OWN cards waits (a permission, a question, a
value ask, a row on its own board that waits on the operator); `board_cards`, additive, counts the
questions relayed onto the session from another seat's or session's board, which `open_cards`
includes and the dock lists, and which never make the row `asking` (until 2026-12-26 they did, and a
chat showed the main session blocked on another seat's question).
"Top-level" is the one test `--continue` and the sidebar read
(`letibot_sessionlog::is_operator_top_level`, applied to the store's row), so a session is not in
the panel and out of the picker: a subagent, a shadow and the review queue's own work are not a
conversation to return to, and a session nobody exposed is not remote control's business. A panel
that listed every row of the box was a task manager. `?all=1` is the escape for a caller that wants
every row the head can see (still no subagent - `head_rows` has never listed one); `?archived=1`
widens that escape and nothing else - it adds the top-level rows put out of sight, which the panel
itself never lists, because both of its tests (`/remote-control` on, and the conversation shape)
skip an archived row.

`held` is the additive key a client reads before it offers Wake. It is `null` on every row a wake
can act on - live or stopped, held by nobody, or held by a claim whose process is gone. It is an
object when another live process holds the session and the daemon serving its folder does not
answer with it, which is exactly when `POST /v1/sessions/{id}/wake` answers `409 held_elsewhere`:

```json
"held": {"box": "lab2x1", "head": "/home/dead/Projects/letibot", "pid": 4242, "since_ms": 1766412345678}
```

`box` is the box the claim names (another machine, or this one), `head` the folder of the holding
daemon when a launcher record places its pid and `null` when none does, `pid` the holder, and
`since_ms` when the claim was taken. The same rule the resume door refuses by decides whether a
row is held (`harnessd::writer::holder`), so the list and a wake cannot disagree. The key was
added without moving the protocol or any fence: a client that ignores it reads the row as before.

### `POST /v1/sessions/{id}/wake`: bring a stopped session back

Owner-only, and `{id}` is the raw `s-…` the panel row carries, not a model id. It resumes the
session in its folder's daemon - starting that daemon when nothing is answering there - turns
`/remote-control` on, and restarts the session's own TTL clock. The model, its endpoint, the
dialect and the recorded point come from the session's row, so a wake that names nothing brings the
session back exactly as it was; an optional `{"model": "provider/model"}` body switches it for the
next turn (an unreadable name is `400 invalid_model` before anything starts).

- `200` answers the row `GET /v1/sessions` spells for it, live.
- `202 {"waking":true,"session":"s-…","message":…}` when a daemon is answering and still working
  through the resume. **This is not a failure**: the session is coming, and
  `GET /v1/sessions/{id}/status` says when it has arrived. A chat that sends its message then is
  answered by it.
- `409 held_elsewhere` when another box holds it, `404 not_in_store` for an id the store does not
  know, `502 wake_failed` with the daemon's own sentence for everything else - a daemon that
  cannot come up, or one that is gone by the time the bound passes.

One line per wake goes to the head-api log: what woke, how long it took, and the folder it came up
in - or why it did not. The list says beforehand which rows would be refused: `held` on the row
(`a_session_held_elsewhere_says_so_in_the_list`), read by the same rule as the refusal.

### `GET /v1/sessions/{model}/verbs` and `POST /v1/sessions/{model}/verb`

A verb is explicit, never parsed out of a chat message: a completion's text is always a prompt, so `/compact` typed into LibreChat reaches the model as words. These two owner-only routes
are the separate door. `GET …/verbs` lists the verbs a chat may run, each as
`{"verb":"effort","args":"[off|low|medium|high|max]","about":"one line"}`; `POST …/verb`
with `{"line":"/effort low"}` runs one and answers
`{"verb":"effort","ok":true,"text":"<what the daemon answered>"}` (`ok:false` when the daemon
refused the line, with its sentence). A verb the daemon knows but a chat may not run - `/login`,
`/gate`, `/supervise`, anything that moves another seat - is `400 verb_not_allowed`; a word nobody
knows is `400 unknown_verb`. `/restart` is not on the list: it ends in a new daemon process and
needs the launcher. `/compact`, `/rename`, `/archive` and `/close` are answered here with the same
frames the TUI's keystrokes send, because the daemon has no slash reply for them.

### `GET /v1/sessions/{model}/status` and `GET /v1/sessions/{model}/modes`

Owner-only, like the lists and the verbs, and addressed by the same `{model}` a chat completes
against - the `<title>@<box>` id, percent-encoded or not, or the session id - so one word names a
session whether or not its daemon is standing. `…/status` answers the facts a chip bar draws, and
one more for a chat's wait line:

```json
{
  "state": "running",
  "board_cards": 0,
  "llm": "glm/glm-5.4",
  "mode": "writes-allowed",
  "ctx": { "resident": 41210, "window": 200000, "cached_pct": 92 },
  "turn_id": "t-…",
  "notice": null,
  "priority": { "set": "auto", "effective": null },
  "progress": { "phase": "prefill", "since_ms": 1767300000000,
                 "prefill": { "total": 32768, "cache": 2048, "processed": 14336, "time_ms": 6200, "estimated": true } }
}
```

`state` is `asking` while one of the session's own cards waits for a person, `running` while a turn
runs, `idle` with neither, and `stopped` when the store holds and exposes the session and no daemon
answers with it. `board_cards` (additive) counts the board questions relayed onto the session from
another seat's or session's board, which the dock lists here and which never make `state` `asking`.
`llm` is what answers it - the model the last turn named, then what the daemon
wired it to, then the store's own choice - and empty means *not known*, never a guess. `mode` is
the point it stands at, in the three words the chat has. `ctx` is the session's last measurement:
the prompt tokens of its last turn, the window it plans its compaction against, and what share of
that prompt the provider served from cache; zeros are **not measured yet**, which a chip draws
differently from a full window. `turn_id` is the running turn's, `null` while idle. `notice` is the
line still standing - the same object a stream carries, and `null` when nothing does; `since_ms` in
it is how long it has been standing, and `0` when the event carried no time. A note is in neither:
it is said in the stream and leaves the standing line standing. `id` in it (`code@ts`) is the
notice's own identity: it is the same on every poll while the event stands, so a client that
dismissed the notice remembers that `id` and hides the notice until a different `id` arrives - a
new line, or a recovery offer - and forgets it when `notice` answers `null`. The server keeps no
dismissal state of its own: a dismissal is the client's, keyed on `id`. A session with
`/remote-control` off is `404`, as every other route. `priority` is the session's `/priority` word: `set` is what the
operator set - `interactive`, `background`, or `auto` when they set nothing - and `effective` is the
word its next model request carries, `interactive` or `batch`, which this route can only state when
the setting is explicit (the `background` setting is what the wire calls `batch`). Under `auto` it is
`null`: the daemon holds that reading, and it turns on who is looking at that moment (see
`POST …/visibility`).

`progress` is what the turn in flight is doing, for a chat that polls while its reply is quiet, and
`null` while no turn runs. `phase` is one of six words; `since_ms` is when that phase began, Unix
ms, and is left out when that is not known - a client then draws the phase with no clock. It is
never the turn's start and never `0`. Each phase carries the one fact that is its own, left out
everywhere else, so a client reads `phase` first and nothing else twice:

| `phase` | the turn is | the key it carries | where it comes from |
|---|---|---|---|
| `queued` | the chat's own prompt waiting in the session's queue | `ahead`: the prompts ahead of it, the running turn counted | the completion that sent it, reading the queue (`GET …/queue`); the row speaks for the latest prompt to join |
| `seat` | waiting for a seat on a full model server | - | the daemon's `model_seat_wait` warning, and a door that says it holds the request for a slot (`DoorQueue`); the send ends the first, a frame that moves or an empty queue the second |
| `prefill` | the prompt at the door, no byte of the answer yet | `prefill`: the door's latest frame as it came - `total`, `cache`, `processed`, `time_ms`, `estimated` - once it sent one | `PromptProgress`; the round's first streamed byte ends it (R523), whatever the last frame said |
| `thinking` | reasoning streaming | - | the last delta's channel |
| `tool` | a call the model proposed running | `tool`: `{name, label}`, the label the word the tool fence spells | `ToolStarted` to its `ToolFinished`; with several running, the newest, as the TUI's row picks it |
| `writing` | the answer's text, or a call's markup, streaming | - | the last delta's channel |

A running call owns the row over a generating round, and a frame that still moves over the door's
queue - the TUI's own rules, read off the same events. Nothing is measured here: every number is
the daemon's, and a phase the wire cannot prove is not answered. The row is folded from the events
head-api's heads already receive (the watch and each completion), so with no head on the session it
is read off the status read's own snapshot instead: the same phases, minus what only the events
carry. A snapshot has a start for a running call and for a seat wait only, so a `prefill`,
`thinking` or `writing` row read off one has no `since_ms`. `progress` is additive: a client that
does not read it loses nothing.

`last_turn` (additive) is the last FINISHED turn's three figures - the ones the TUI header draws
after the model, so a chat's header and the terminal's say the same about the same turn:
`{"tok_per_s": 44.9, "duration_ms": 12340, "out_tokens": 554}`. They are read off that turn's own
`usage` and `timings` (`TurnState::header_figures`), the source the terminal reads, and a figure
nobody measured is left out rather than zeroed: a rate needs 250 ms of decode and 32 output tokens,
a duration 250 ms of wall clock. `duration_ms` is the round's own clock - a status read holds no
turn clock, and one round is the ordinary turn. The whole key is absent - not `null` - while a turn
runs (its numbers are that round's, not the last turn's), before the first turn ends, and for a
session no daemon answers with; `out_tokens` is present whenever the key is.

`…/modes` answers `{"modes":[{"mode","about"}],"current"}`: the three points a chat has words for,
narrowest first, each with what it lets through unasked. The harness names six points; these three
differ on that one axis, so `automode` - which asks for every write - reads as `default` and
`automode-edits` as `writes-allowed`. `current` is the session's own recorded point, or its
project's, which is where the daemon opened it when nobody moved it.

### `GET /v1/sessions/{model}/children` and `GET …/children/{child}/transcript`

Owner-only, and addressed by the same `{model}` a chat completes against. A chat that watches a
session usually wants what that session is *running* rather than what it is saying: the subagents it
spawned, and one of their conversations.

```json
{"children":[{"id":"s-1797…","title":"fix the fence","state":"running","model":"glm/glm-5.4",
  "started_ms":1797947423000,"last_message_preview":""}]}
```

The list is the daemon's own session list filtered by the rule the TUI's subagent pane folds with
(`SessionBrief::is_child_of`), so a chat and a head cannot disagree about who is whose child: a
fork, a shadow and a queue review are not children here either. `title` is the session's title, or
its short id while it has none. `state` is `running` while a turn generates, `done` when its stored
conversation ends on an answer, `stopped mid-turn` when it was cut and no daemon holds it, `idle`
when a daemon holds it and nothing runs, and `stopped` when the store holds it and nothing answers
for it. `last_message_preview` is the first line of its last answer, without the tool-call markup a
server echoed as text - a whole DSML block or an opener still arriving - bounded to 200 characters,
and empty while it has said none. `context_tokens` is the size of its context, left out until one is
known. A session the store holds with no daemon standing is `502`
`no_daemon`: there is no list to read.

`…/children/{child}/transcript` is read-only - a chat never prompts a subagent - and answers one
page of the child's rows:

```json
{"child":"s-1797…","total":14,"dropped":0,"next_before":4,
 "rows":[
   {"i":4,"kind":"user","speaker":"operator","text":"fix the fence","ts":1797947401000},
   {"i":6,"kind":"assistant","text":"Reading it now.","truncated":false,
    "calls":[{"id":"call_…","name":"read"}]},
   {"i":7,"kind":"tool","call_id":"call_…","block":"<the letibot-tool fence>"}]}
```

`?limit=` is how many rows (default 50, at most 200) and `?before=` the ordinal to stop at: a page
is the newest `limit` rows below `before`, kept in transcript order, and `next_before` is the
ordinal to ask with for the page one row older - `null` when the page reaches the top. `total` is
every row the read handed over and `dropped` the ones its view no longer carries. `i` is the row's
place in the transcript, so a kind the page does not draw - a system row, an offer, a segment mark,
and reasoning unless `?reasoning=1` - is a hole the cursor walks over, never a renumbering. A tool
row's `block` is the same fence [the completion stream](#the-tool-fence) sends, so it is a
preview; `open_cards`, when the child has any, is the dock list `GET /v1/cards` answers for it. A
`{child}` that is not this session's child is `404 no_child`, and the rows come from the daemon's
own read (`Peek` with `PeekShape::Rows`), which answers a child this daemon holds from its hub and
one it does not from the store.

### `GET`, `POST` and `PATCH /v1/sessions/{model}/todos`

The session's todo board - the rows its own board pane draws - read, and written where the person
writes. Owner-only.

```json
{"todos":[{"content":"land the fence - one row per call","status":"in_progress","by":"model",
  "needs":[{"kind":"row","content":"write the goldens"}]}]}
```

The read is the daemon's own bootstrap read (`ListTodos`), so the words are the wire's and nothing
is added: `status` is `pending`, `in_progress`, `completed`, `postponed` or `cancelled`, and `by` is
`model`, `operator`, `queue`, `Parent <id>` or `Peer <handle>`. `needs` is the row's edges as the
daemon holds them. `when` - a head's own timer on a row - is not carried: a chat acts on a row's
words and state.

`POST` with `{"content":"…","status"?:"…"}` adds a row; `PATCH` with `{"content":"…",
"status":"…"}` moves the state of the one row with exactly those words. Both answer
`202 {"accepted":true,"content":"…","status":"…","by":"operator"}`: the frame is queued behind
whatever the session is doing, and `GET …/todos` is where it is read back. A row written from here
is the person's own (`by: "operator"`), which is also the only kind these doors move: a row
`by: "model"` is `403 not_yours`, because the daemon keeps a separate half of the frame for moving a
model's row and the TUI is where a person uses it. Words the board does not hold are `404 no_row`,
the same words said twice are `409 already_there` - a row's words are its key - a body with no
`content`, an empty one or one over the board's 4 KiB is `400 no_content`, and a `status` outside
the five words is `400 bad_status`.

### The tool fence

Each tool call arrives in the assistant's content as a fenced JSON block (`letibot-tool`) followed
by the plain-text line between comment markers, so a client that does not parse the fence still
shows `> bash: cargo test -p x - ok, 412 passed`. The fence is a **preview**. Its `version` stays 1: a deployed client drops a fence whose version it does not know, and every key added since is one an older parser ignores, so new keys are added without a bump:

```json
{"version":1,"id":"call_…","name":"bash","target":"cargo test -p x","outcome":"ok",
 "summary":"412 passed","output":"…first 4000 characters…\n… truncated","output_bytes":18412,
 "output_truncated":true,"args":{"command":"cargo test -p x"},"args_bytes":26,
 "args_truncated":false,"spill":"0123456789abcdef"}
```

`args` is the object the model sent while the whole text is JSON and fits the 2000-character bound,
and the bounded text as a string when it does not - a cut call is never shown as half an object.
`output` is the first 4000 characters of what the session's row holds. `output_bytes` is what the
whole output weighed, so `output_truncated` is true both when this fence cut the preview and when
the row itself is a seam of a result the daemon spilled; `spill` then names the 16-hex locator, and
is absent when nothing spilled. A call that changed a file carries `edits` too - the diff cards
[The files a turn changed](#the-files-a-turn-changed) above describes - and leaves the key out when
it changed none. Every v1 key keeps its meaning, and `version` says which shape a client is reading.
`label` is the words a person reads for the tool and `server` the MCP server it was mounted from,
both from the one table the TUI's tool row reads; `name` stays the raw id the fork parses.

### `GET /v1/sessions/{model}/tool/{call_id}`

The other half of the fence, owner-only like every route under `/v1/sessions/`: the whole arguments
and the whole output of one call, read from the session's own rows.

```json
{"version":1,"id":"call_…","name":"bash","target":"cargo test -p x","outcome":"ok",
 "args":{"command":"cargo test -p x"},"args_bytes":26,"args_truncated":false,
 "output":"<the whole output>","output_bytes":18412,"full":true,"spill":"0123456789abcdef"}
```

Nothing is bounded here, and the fence's `edits` are not repeated: a card draws the diff from the
fence alone. A result that spilled is read out of the project's spill directory - the
one `read_spill` reads - by the 16-hex name the row's seam carries, which the store refuses unless it
is 16 hex digits, so no payload can point out of that directory. `full` is the honest word about
`output`: when the file is gone (evicted, or spilled on a box this bridge cannot see) the route
answers with what the row kept and `full: false`, still naming the size the seam gives. `spill` is
present only when the output spilled. A call id the session does not hold is `404` with code
`no_call` - another session's call id is not this session's to hand out; a model no exposed session
answers to is `404` `no_session`; a daemon that will not answer the read is `502` `no_daemon`.

### `GET /v1/sessions/{model}/queue` and `DELETE /v1/sessions/{model}/queue/{id}`

The queue waiting behind a session's turn, for a chat that shows what is lined up and lets a
person take a row back. Owner-only, like the lists and the verbs, addressed by the same `{model}`
a chat completes against. The daemon owns the queue; these routes read it and retract from it, and
a row whose turn has started is simply not in it. A daemon speaking a protocol below 93 answers
neither: `502` `{"error":{"code":"daemon_too_old",...}}`.

`GET` answers `{"queued":[…]}` in the order the rows will run, each row:

```json
{"id": "h2-1", "text_preview": "fix the tests please", "ts": 1766412345678}
```

`id` is the row's daemon-side id (`h<head>-<n>`), `text_preview` the prompt folded onto one line
at most 120 characters - a cut prompt ends in `…` - and `ts` the millisecond it joined.

`DELETE …/queue/{id}` takes that one row back while it still waits: `200 {"withdrawn":"h2-1"}`.
A row whose turn started, one already taken back, or one never queued here is `404`
`{"error":{"code":"not_queued",...}}` with the daemon's own sentence - the take-back names its row
and never guesses at another. The withdrawn row never reaches the model; the completion that
queued it gets no answer of its own and closes on the server's first-token patience, like any
prompt whose turn never starts.
### `GET /v1/sessions/{model}/history`

A chat that opens a session it did not start has nothing to show: the completion route ignores
LibreChat's own `messages`, and the conversation lives on the daemon. This owner-only route replays
it. `?limit=` is how many rows a page holds (default 50, a larger number clamped to 200, `0` or a
word is `400 bad_request`); `?before=<seq>` is the cursor the previous page answered, and an empty
or unnumbered one is `400 bad_request` as well. A page is the newest rows and the items inside it
oldest first:

```json
{
  "items": [{"seq": 0, "role": "user", "text": "fix the migration", "ts": 1700000000000, "turn_id": "s-…#t0#0"}],
  "before": 7,
  "total": 8
}
```

- `seq` is the row's own number in the transcript and `ts` its creation time in ms, so a page names
  the rows it skipped and `before` is the number the next page ends at - `null` on the oldest one.
  `total` counts every row of the session's current transcript, including those that render as
  nothing, so a client knows how much is left.
- `role` is one of `user`, `assistant`, `tool`, `notice`, `card`, and `text` is the markdown exactly
  as the live stream renders it: a tool row is the fence [The tool fence](#the-tool-fence) describes,
  built by the same call on the same stored row, so its bytes - `version: 2`, `args`, `edits`,
  `label` and all - are the ones the stream sent for that call; a card is the same `letibot-card`
  fence, with `settled: true` and what was answered in `note`.
- A `notice` item also says what it is, in keys beside `text` that an older client can ignore.
  `of` is `monitor` (a monitor's firing, its `beyond the ask` note), `room` (one room message),
  `meanwhile` (a held digest of several), `offer`, `peer`, `parent`, `session`, the `[tag]` word of any other
  tagged notice (`job`, `task`, `todo check`, ...), or `other`. A row that carries room messages
  also has `messages`, one `{room, from, seq, text}` each in order: `from` is the printed handle
  (`null` for the room's own digest), `seq` the message's number in its room (not the item's `seq`),
  and `text` the body without the room's `> ` quoting. An `offer` row - the line a round offered the
  model - also has `offer`: `{kind, target, title, score, body, mark}`. `kind` is `skill`, `note`,
  `todo`, `done` or `recall`, `target` the skill's name or the note's path, `title` the card's
  headline, `body` what a click opens, and `mark` is `loaded` or `read` once a later row took it up,
  else `null` (an older page looks 32 rows past its end). None of it was sent to the model; `text` was. A live `row` always has `mark: null`.

  ```json
  {"seq": 12, "role": "notice", "text": "#41 [host] from cc@rano (session) to all, passing by\n> gate is green",
   "ts": 1700000000000, "turn_id": "s-…#t0#3", "of": "room",
   "messages": [{"room": "host", "from": "cc@rano", "seq": 41, "text": "gate is green"}]}
  ```
- The completion stream's `row` event carries the same item shape live (see **Rows beside the
  chunks** above), so a chat that follows the session and one that reloads draw one record.
- What is not a message is not replayed: reasoning, an assistant row that carries only calls, the
  `ask_user_question` tool row (the card is its rendering) and the operator's answer row (it is the
  card's `note`), plus any kind this build does not read. A permission decision is no message of its
  own either; the tool row it stopped is, with its outcome. A card's answer is read from the row
  after it - rows just beyond the page are read for that, so a card as the page's last row still says
  what was answered.
- `turn_id` names the turn a row belongs to: `<transcript id>#<seq of the row that opened it>`,
  and `null` for rows before the first prompt. The operator's prompt opens a turn, and so does a
  **wake**: an agent's or a peer's row - a `[meanwhile]` batch, a room message, a `[restart]` or
  `[reseat]` notice - that follows a finished answer (an assistant row with text and no calls) or a
  restart or reseat row. That row's item also carries `wake: true`; nothing else does. A delivery
  that lands inside a running turn keeps the current turn. A chat groups rows into messages by
  `turn_id`, and until 2026-12-26 every wake turn inherited the operator's, so several wakes merged
  into one message. The rows just above a page are read to find it - up to 512 of them - so a turn
  longer than that has no id on its oldest rows. An operator line typed to steer a running turn
  opens a turn of its own: the store keeps nothing finer.
- Paging reads the session's **current** transcript, not the chain of transcripts a compaction
  forks, because a compaction's replaced rows are not what the session answers from: they are not
  replayed. The page is read from the session store, which lags the live log by a beat.
- A model no exposed session answers to is `404`; a session with no rows yet is
  `{"items":[],"before":null,"total":0}`. The route is read-only: `POST` is `405`.

### The media fence

A call that made something a person can look at - the picture a `read` or a `screen` returned, the
STL a CAD server wrote, the clip one rendered - puts a second fence (`letibot-media`) right after
the tool fence of the same call, with the plain-text line between the same comment markers:

```json
{"version":1,"call_id":"call_…","items":[{"id":"m-3f1a2b4c5d6e7f8091a2b3c4","kind":"image",
 "mime":"image/png","name":"shot.png","bytes":18412,"width":1024,"height":768}]}
```

The fence carries **no byte** of the media. A base64 picture written into a completion goes through
every renderer, every log line and every scrollback between the daemon and the browser, and the
session's row already holds it once: the fence names the item and the route below brings it.

* `kind` is `image`, `model`, `video` or `file`.
* `mime` is the type the row sniffed from the bytes, or - for a file the call only named - the type
  its extension claims. `name` is the file's own name and never its path: a completion is readable
  by every token that may chat, and the workspace layout is not a fact for it.
* `bytes` is the file's size, and is absent when it could not be measured. Absent is not 0.
  `width`/`height` are a picture's pixels, and only a picture's - a model has none to claim.
* The fallback line says the same in one line: `> media: shot.png - image image/png, 1024×768, 17 KiB`.

An item is made of one of two things, in this order: the bytes the call's row carries in its own
`media` field - what `read`, `screen` and an attached file put there, a picture or a PDF - or, when
the row carries none, the file the call's **arguments** name whose extension is one of the media
kinds. A model or a video is never in the row's `media`: that field rides the model's multimodal
payload, so a CAD server's STL reaches the session as a path and nothing else (the same rule the
TUI's viewer follows, [docs/media-viewer.md](media-viewer.md)), and the path in the arguments is
what the fence is drawn from. A name whose extension is none of them makes no item at all - the tool
fence already names that file, and its diff.

`id` is `m-` and the front of a SHA-256 over the session id, the call id and the item's slot. It is
not a path and carries none of one, and it is another string in every session.

### `GET /v1/sessions/{model}/media/{id}`

The bytes one media fence names, owner-only like every route under `/v1/sessions/`: the answer is
the file as it is, with the item's own `Content-Type`, a `Content-Length`, `Cache-Control: no-store`
and an `inline` `Content-Disposition` carrying its name. A PNG comes back as a PNG.

* A row's own media is answered out of the row, so it does not depend on the file still being there.
* A file is read from the session's workspace. One that resolves outside it - an absolute path that
  is not under the workspace, a `..` that walks out of it, a symlink that points there - is `403`
  `outside_workspace`, and is not read at all. The fence still names it, because naming what the
  tool touched is the fence's job and holding the boundary is the route's.
* A file over **64 MiB** is `413` `too_large` naming both numbers. The cap is checked against the
  file as it stands when the route is asked, not as the fence measured it.
* An id the session's rows hold no media for is `404` `no_media`: the id is re-derived from those
  rows rather than kept in a table, so another session's id is simply not here. A file the fence
  named that is gone is `404` `no_media` too. A model no exposed session answers to is `404`
  `no_session`; a daemon that will not answer the read is `502` `no_daemon`.

### `GET /v1/sessions/{model}/models`, `POST …/model` and `POST …/mode`

What answers the conversation, and what it may do unasked. Both are owner-only, like the
verb routes, and `{model}` is addressed the same way.

`GET …/models` is the TUI's model picker, read off the daemon's own `Settings` rows:
`{"current":"glm/glm-4.6","models":[{"id":"local","label":"local","window":null,"hosting":"self","current":false},…]}`.
Only the rows this box can take are listed - a door a key is held for, or one that needs no
credential - and the conversation's own row is always among them, so exactly one row carries
`"current": true`. `hosting` is `self` for a row that needs no credential and `cloud` for one a key
is held for; `window` is the count the catalogue spells beside that model (`262144`), or `null`
where it says nothing. Which doors a box holds keys for is a fact of the box, so the list itself is
not a contract; its shape is.

`POST …/model` with `{"llm":"provider/model","when":"now"}` sends the daemon's own `/models` line and
answers `{"current":"…","applies":"now"}`. `when` is `now`, `turn_end`, `next_round` or
`on_compaction` (the daemon's hyphenated spellings are taken too) and defaults to `turn_end`;
`applies` says which moment the switch took, so a `turn_end` asked of a running turn answers
`"applies":"turn_end"` with `current` still the model that turn started on, and `on_compaction`
stands at `"on_compaction"` until a fold comes. A door this box cannot take is `400 unknown_model`
with the daemon's own sentence; a `when` that names no moment is `400 bad_when`. A door whose
window cannot hold the conversation is moved onto by folding first, written by the model being left
when it answers and by the new door otherwise. When neither fold lands the answer is
`409 window_too_small`, carrying both counts -
`{"error":{"code":"window_too_small","resident":526000,"window":262144,"message":"…"}}`.

`POST …/mode` with `{"mode":"default"}` moves a permission point, in the words the daemon's parser
takes - `default`, `read-only`, `writes-allowed`, `automode`, `allow-all` - and answers
`200 {"mode":"always-ask"}` with the point as the daemon's `mode` row spells it, so `writes-allowed`
answers `writes allowed`. A word that names no point is `400 unknown_mode`, and nothing is sent.

`allow-all` is the one point this server will not grant on a program's word: it asks instead, and the daemon puts that card in front of a terminal's head only - never the
program's. With a person's head attached the route answers `202 {"pending_card":"h5:h3-1"}` and
nothing moves until somebody answers; with none it is `409 refused` in the daemon's words, naming
the command that opens a head. The dock lists the open ask as this session's own card -
`{"req_id":"…","kind":"mode","owner":"session",…}` from `GET /v1/cards`, kept by this server until
the daemon settles the ask - and answering it from the dock is the daemon's refusal (409), because
a `remote` head cannot give a person's consent. The card leaves the dock when the terminal answers.

### `POST /v1/sessions/{model}/visibility`

Owner-only, addressed the same way. Whether a person is looking at this conversation **right now**,
which is what decides which of the box's two llama-server queues its next model request claims: `{"visible":true}` while the page is open and in front of somebody, `{"visible":false}` when
it is hidden, minimised, or a tab behind another. The answer is `200 {"visible":<the word said>}`;
a body with no boolean `visible` is `400 no_visible` and nothing is sent, and a daemon too old to
take the frame is `502 daemon_too_old`.

The daemon holds the rule; this server only carries the word, on the head identity the page's own
pings use, so the `true` a completion carries lands on the head the next completion attaches as.
A turn claims the `interactive` queue while a person can see the session and for 120 s after the
last **positive** sign - a `visible: true`, or a prompt typed at that head - and the `batch` queue
otherwise, so a hidden terminal cannot keep its seat at the front of the box's server by keeping up
with the stream: acks are not a positive sign, and neither is `visible: false`. A head that has never
said the word at all - an older build, a head-api probe - counts as visible while it is attached.
On a self-hosted door the `X-Llama-Priority` header rides every request, so a reading that is not
interactive says `batch` out loud rather than saying nothing - and silence on that header is what the
server reads as interactive.

`/priority interactive|background|auto` (a verb, above) outranks every fact including this one:
the two words are the operator's whatever the page says, and `auto` is the rule above. The word is
kept on the session's own row and is not inherited by a child.

### Cards

A permission or question card raised during the turn is streamed as a markdown block with
numbered options and the stream ends; the turn stays parked on the card. The next completion to
that session answers it through the same frame a TUI head sends:

- a number (`1`, `2`, ...) or an exact label chooses an option; for a permission that sends
  `Answer`, for a question `AnswerQuestion`;
- any other text on a **question** is the head's `Reply…` row: the words go back as the
  person's own answer, with no option index.

A permission card lists its `allow_always` rung as a normal choice, carrying `"kind": "allow_always"`
and the `"rule"` its label backticks (the default glob), and its fence option is enabled with that
rule. Answering it sends the same `Answer` frame a TUI head sends, with `pattern` (trimmed; absent or
empty takes the choice's `rule`) as the glob the durable rule writes. A `pattern` on any other choice
is 400 `pattern_not_allowed`; a board card never offers the rung and keeps refusing it.

### The box's rooms

Owner-only, like the session lists - and unlike every other route, these answer for the BOX and not
for one session. The rooms live on the host's room coordinator, and head-api opens the same
operator seat on it that the TUI's room pane speaks through (`Seat::Operator`, the token the
coordinator writes beside its socket). So a chat reads what the operator reads, and a chat that
writes one says the line **as the operator**: the author is `operator`, exactly as the TUI's room
pane has it, and no body field can name another.

| route | what it answers |
|---|---|
| `GET /v1/rooms` | `{"rooms":[{"room","members","last_seq","unread"}]}`: every room this seat may read - the host room, every project room, and any room the seat was invited into. `dm` is not on the list; it is read by name. |
| `GET /v1/rooms/{room}/messages?since=&last=&thread=&before=` | `{"messages":[…],"last_seq"}`: the room's lines, oldest first, each `{"seq","ts","room","say","author","kind","to","thread","text"}`: `kind` is the author's seat, `say` the line's own kind word (`post` when it named none). `since` is the `seq` to read after (default 0), `last` the newest N (at most 200), `thread` one thread by its root `seq`, `before` only lines under that `seq`: one page back. |
| `POST /v1/rooms/{room}/messages` | `{"text","to"?,"thread"?,"kind"?,"attachments"?}` in, `201 {"seq":<the line's seq>}` out. `kind` is `post` (default), `fyi`, `ask`, `blocker`, `decision` or `announce`. `attachments` is up to 4 blob ids, each a string or `{"id","name"}`; each is named in the text as `![name](blob:ID)`, and `text` may be empty when there are pictures. A line with pictures reads back with `"attachments":[{"id","mime","name","bytes","w"?,"h"?}]`. |
| `POST /v1/rooms/blobs` | the raw bytes of one picture (png, jpeg, gif, webp; the type is read from the bytes) or one text file (`X-Filename` ending `.txt`, `.text` or `.log`, UTF-8 without NUL, stored as `text/plain`), `X-Filename` optional and percent-encoded, at most 8 MiB. `201 {"id","mime","name","bytes","w"?,"h"?}` out; `415 bad_mime`, `413 blob_too_large`. |
| `GET /v1/rooms/blobs/{id}` | one blob's bytes from the coordinator's store under its own type, `ETag` the id, cached as immutable; `404 unknown_blob`. |
| `GET /v1/rooms/events` | an SSE stream: one `message` event per line said in the operator's rooms, its `data` being one row of the shape above (its `room` says which room to file it in), a `mark` event (`{"room","seq","pinned","reactions"}`, `pinned` being `{"by","ms","author","ts","text","say"?}` or null) when a pin or a reaction moves on a line the operator may read - made here, in the TUI, by a seat or on a linked box, and a keepalive comment every 15 s. |
| `GET /v1/rooms/{room}/pins` | `{"pins":[{"seq","by","ms","author","ts","text","say"}]}`, newest pin first. A pin keeps the line's words, so the strip reads it after the ring has dropped the line. |
| `POST /v1/rooms/{room}/pins` | `{"seq","on"?}` in (`on` defaults to true), `{"room","seq","pinned"}` out. |
| `POST /v1/rooms/{room}/reactions` | `{"seq","emoji","on"?}` in, `{"room","seq","reactions"}` out. A reaction is a mark, not a line: it wakes nobody. `emoji` is one word of 1 to 16 bytes (`400 bad_emoji`). |
| `GET /v1/rooms/announcements` | `{"announcements":[{"room","seq","by","ms","author","ts","text"}]}`: every pinned `announce` line across the operator's rooms, newest pin first. A chat draws them as banners with no dismiss; unpinning the line resolves it. |
| `GET /v1/rooms/{room}/search?q=&last=` | `{"messages":[…],"last_seq"}`: lines whose text holds `q`, newest first, over the room's whole log. |

A message row also carries `refs` (`[{"kind","id"}]`, the rows it is about - the room's own `say`,
`nick` and `relays` kinds are left out), `reactions` (`[{"emoji","count","by","mine"}]`, `mine`
being the operator's own) and `pinned` (`{"by","ms"}`) when it has them. A pin or a reaction on a
line the room no longer holds in its window is `404 no_message`.

`{room}` is whatever the room is called - `host`, `dm`, or `project/<key>` - and a project room's id
holds a `/` of its own, so the room is everything between `/v1/rooms/` and `/messages`,
percent-encoded (`project%2Fa156c9c34c8e`) or not.

The `kind` of a message row is the AUTHOR's seat - `operator`, `session`, `external`, `harness` -
not the `kind` a post may name; a `fyi` line reads back with `kind: "session"` when a session said
it.

The room's own rules are the route's rules. A line over the room's 4000-byte cap, a `to` that names
nobody, a post the room will not take: the answer is the room's refusal, `400` with **its** code and
**its** sentence - `{"error":{"code":"chat_too_long","message":"…4000 bytes…"}}` - and nothing was
said. A room no derivation would have written is `404` `unknown_chat_room`, a project room of
another box is `404` `not_your_room`, and a word `kind` does not name is `400` `invalid_kind` before
a frame is sent. No coordinator at the socket is `503` `room_unreachable`, naming the socket - never
an empty list a chat could mistake for a quiet box.

Reading moves nothing. `GET …/messages` is the room's own read, so the operator's inbox cursor
stands exactly where the TUI left it and the `unread` counts do not fall because a chat looked. The
live stream is the one thing that does move it: the coordinator marks what it pushes to a
non-session seat as seen, which is what it does to the TUI's seat when the same line is drawn
there. A line posted through the API reaches every open stream too, the poster's own included - the
room never pushes an author their own words back, and every stream here IS the author.

```json
{"rooms":[{"room":"host","members":3,"last_seq":412,"unread":2}]}
```

```json
{"messages":[{"seq":412,"ts":1766412345,"author":"cc@letibot","kind":"external",
"to":null,"thread":null,"text":"the gate is green"}],"last_seq":412}
```

`POST /v1/rooms/host/messages` with `{"text":"the gate is green","kind":"decision"}` answers
`201 {"seq":413}`.

## The seats

The seats are what a chat's seat pane draws: every seat the coordinator knows across the boxes it
is linked to, each one's board, and the operator's DM thread with it. The list and the thread come
from the coordinator's operator seat, the same connection the rooms routes use; the boards come
from this box's store, where the daemon and the Claude Code bridge write them. A seat on another
box has no board here and its `open_rows` is `null` rather than an empty board it never read.

| route | what it answers |
|---|---|
| `GET /v1/seats?all=1` | `{"seats":[…]}`: every seat the coordinator knows, each `{"id","name","kind","box","live","who","open_rows","last_activity_ms"}` - the stable seat id, the printed `name@box` handle, `cc-seat` or `session`, the box it is on, whether the coordinator holds its connection, its `who` line, its open board rows (`null` off this box) and when it was last active. A Claude Code seat whose board is here adds `updated_ms`, when the board was last written. `?all=1` adds the local store's subagent sessions (`"subagent": true`, the parent named in `who`), which the coordinator's `who` never lists. |
| `GET /v1/projects` | `{"projects":[…]}`, newest activity first: every project in `~/.config/letibot/projects.toml` (read on each request; missing file = none) and an auto-project for every other folder a session or seat is in, named by its folder label (`label@box` when a registry row has the label). A package clone (a git worktree under the cache, firecode copies included) is its origin repository's, read from its `.git` file on this box - also when the session is placed on another box, since its row keeps this box's workspace path and the host is only where its tools run. A seat is placed by the project key its own box sends in its roster row (`project`); only a box that sent none is placed by the repository label its roster line names. Each row `{"name","registered","folders":{box:path},"boxes":[{"box","folder","path","key","rank"}],"prefer","keys","default_box","model","mode","engine","members","sessions","live","seats","open_cards","open_rows","last_activity_ms","repos":{box:[path]}}`. A project may have several repositories on a box (`repos` in the registry, `docs/config/projects.toml.md`): `folders` and a `boxes` entry's `folder`, `path` and `key` are the box's first one, `repos` lists all of them, as does the `repos` of each `boxes` entry (`[{"folder","path","key"}]`), and `keys` has every key. Sessions and seats in any of them are counted. `boxes` are candidates best first (`prefer`, then `default_box`, then by name); `default_box` is the first of them, a preference and not a home. A registry that does not parse is `500 registry_unreadable`; a dark coordinator adds `rooms_error` and counts no seats. |
| `GET /v1/projects/{name}` | The same row, with `sessions` (the `/v1/sessions` rows), `seats` (the `/v1/rooms/who` rows) and `board` (`[{"seat","name","rows"}]`, open rows of its seats and stopped sessions) as arrays, and `rooms` (`[{"room":"project/<key>","box"}]`, one room per repository of each box). `packages` is the `GET /v1/packages` rows with a change in this project. `404 no_project` for a name neither the registry nor a folder has. |
| `PUT /v1/projects/{name}` | Save as project: `{"folders"?:{box:path},"repos"?:{box:[path]},"prefer"?,"model"?,"mode"?,"engine"?}` appends `[project.<name>]` to the registry (`members = ["operator"]`), comments, `[scheduler]` and schedule rows kept as written, through a temporary file and a rename. One of `folders` and `repos` is required; a box in both has the `folders` path first, and the row is written with each box's first repository in `folders` and a box's list in `repos` when it has more than one. Each folder is checked on its box first (`local` is written as this box's name). `201` answers the `GET /v1/projects/{name}` body. `400 invalid_project` (name not 1-64 of `[A-Za-z0-9_-]`, no folders, `prefer` naming a box without one), `409 project_exists`, `400 unknown_folder`, `400 unknown_host`, `502 host_unreachable`, `500 registry_unwritable`. Rows are added, never replaced. |
| `GET /v1/packages` | `{"packages":[…]}`, last moved first: each `{"id","name","milestone","state","owner_state","created_ms","updated_ms","changes":[{"project","repo","branch","base_sha","state","created_ms","updated_ms"}]}`. A package is one task over one or more repositories, with one change per `repo` (the main checkout on this box, or the remote of one with none here); `project` is the project that repository is in, and several changes may share one. A package's `id` is also its session's, and `milestone` the id of the milestone it is part of, or `null`. A `state` is `briefed`, `working`, `pushed`, `checked`, `reviewed`, `stacked`, `landed`, `deployed` or `closed`, and the package's is its least advanced change's. `owner_state` is the session's lifecycle word (`live`, `closed`, …; `null` with no owner row). `leticode_start` with a `package` records one, `briefed`; nothing moves the state on yet. |
| `GET /v1/packages/{id}` | The same row. `404 no_package`. |
| `GET /v1/repos` | `{"repos":[…]}`: every checkout this box has recorded, `{"name","owner_name","remote_url","box","path","seen_ms"}`. `name` is the remote URL's last segment without `.git`, `owner_name` is `owner/name` for a box where two repositories share a name. |
| `GET /v1/repos/{repo}/changes?base=&head=&w=` | One range: `{"repo","path","whitespace","base":{"ref","from","sha"},"head":{"ref","sha"},"merge_base","commits":[…],"totals":{"added","deleted","files"},"files":[…],"files_total","truncated"}`. `base` defaults to the branch's upstream, else `main`, else `master` (`from` says which), and the diff is always taken from the **merge base**, so a branch behind its base shows no deletions it did not make. `w=1` is `git -w`. Each commit is `{"sha","short","subject","at","author","files","added","deleted"}` (`null` counts for a merge or an empty commit). Each file is `{"path","old_path","kind","added","deleted","binary","folded","truncated","hunks":[…]}`, `kind` one of `modified`, `new`, `deleted`, `renamed`, `copied`, `typechange`; `folded` is `"generated"` (a lockfile, a bundle, a source map), `"large"` (past 400 changed rows) or `null`; it says why the card starts closed, and a folded file still carries its counts and its hunks, so the card opens it. A hunk is `{"old_start","old_lines","new_start","new_lines","heading","lines":[{"op","old","new","text"}]}` with `op` one of `context`, `add`, `del`, `nonl`, `heading` git's own function text and the numbers git's. `totals` covers every file; past 200 files `files` is cut and `truncated` is true. |
| `GET /v1/repos/{repo}/changes/commit/{sha}?w=` | One commit as a range against its first parent (`{"commit":{"sha"}}` added); a root commit is read against the empty tree. |
| `GET /v1/repos/{repo}/file?sha=&path=&w=` | `{"repo","path","sha","whitespace","truncated","hunks":[…]}`: one file's hunks re-fetched at one commit. `404 no_change` names the ref git refused, `404 no_repo` the repository, `404 missing_param` a read without `sha` or `path`. |
| `POST /v1/folders/check` | `{"host","folder"}` -> `{"host","box","folder","path","ok","dir","git","project","registered","why"}`: what the folder is on that box, asked over the start chain's ssh for another box (read only). `path` is resolved there (`~` is that box's home), `project` the registered or auto project it would be in. `400 invalid_request` for a relative path, `400 unknown_host`, `502 host_unreachable`. |
| `GET /v1/seats/{id}/todos?all=1` | `{"seat","rows","updated_ms"}`: that seat's board as the MCP `todos` tool shows it - every row with its `status`, `by`, `when` and `needs`. Finished and struck-off rows are left out unless `?all=1`. `updated_ms` is when a Claude Code seat's board was last written, `null` for a session. |
| `GET /v1/seats/{id}/messages?since=&last=&before=` | `{"messages":[…],"last_seq"}`: the operator's DM thread with that seat, both directions, in the room's own message shape; `last` and `before` page the dm room before it is filtered. Reading moves no cursor. |
| `POST /v1/seats/{id}/messages` | `{"text"}` in, `201 {"seq"}` out: one DM said **as the operator** to that seat, over the same connection the rooms route uses. |
| `POST /v1/seats/{id}/todos` | `{"content","room"?,"seq"?}` in, `201 {"seat","content","line_seq"}` out: one row on the seat's board, the operator's. With `room` and `seq` the row's words end `(from <room>#<seq>)` and a thread reply on that line (`fyi`, wakes nobody) carries a `todo` ref `<seat id>#<row words>`, so each side links to the other. A session's board is written through its daemon (`502 no_daemon` when none stands); a Claude Code seat's row is dropped in its bridge's filed folder beside the store and joins its board on the bridge's next sweep. A row the board already holds is `409 already_there`. |
| `GET /v1/seats/events` | an SSE stream: `event: message` for a DM the operator sends or a seat says to the operator (the room's DM row), `event: board` for a board that moved (`{"seat","rows"}`, the seat's open rows), and a keepalive comment every 15 s. The boards are read from the store once a second, because a bridge's board never reaches the coordinator. |
| `PATCH /v1/seats/{id}/todos` | `{"content","status"}` in, `202 {"accepted":true,"changed","seat","content","status","by":"operator"}` out: the state of one of the **operator's own** rows - `completed` marks it done, `pending` opens it again, and the five words of the session board are taken (`pending` when absent). The act the TUI's `x` toggle and `/todo done N` perform, through the same doors: a session seat's half is replaced through its daemon (`502 no_daemon` when none stands), and a Claude Code seat's move is dropped in its bridge's filed folder and joins the board on the next sweep. A row the model wrote is the model's to move and is `403 not_yours`, except on a Claude Code seat, where `postponed` sets it aside and `pending` puts a row set aside back (the TUI's `/todo postpone`); a row the board lacks is `404 no_row`; a row already in that state is accepted again with `changed: false` and nothing is written. |
| `POST /v1/seats/{id}/todos/answer` | `{"content","question","choice"?,"note"?,"text"?,"abstain"?}` in, `200 {"seat","content","question","answered":true,"already","reply"}` out: the operator's answer to the question a board row waits on - **the explicit act on that row, and the only thing that answers it; typed chat text never does**. `content` is the row's exact words and `question` the edge as `needs` spells it; the answer is `choice` (1-based, with an optional `note`), `text`, or `abstain`, one of them. It is the act the TUI's question card performs (`AnswerTodo`): on a session seat the daemon applies it and tells the model, or, when the session is not open, the stored board is settled and the session reads it when it next opens (`409 held_elsewhere` if another live process holds the session); on a Claude Code seat the store is written and the bridge adopts it, which wakes the seat. A question already answered answers `already: true` with the reply that stands and writes nothing, a row not waiting on that question is `409 no_question`, a missing row `404 no_row`, an answer the options refuse `400 invalid_answer`. |

`{id}` is the seat's stable id (`lab1x1/s-…`, `lab2x1/cc-…`), its principal, or its printed
`name@box` handle; a `/` in the id is the seat's own and is percent-encoded or not.

`/v1/seats` and `/v1/rooms/who` rows also say whether the seat can act, from the coordinator's
derived state: `state` (`stopped`, `unknown`, `rate_limited`, `provider_error`, `waiting`,
`in_turn`, `idle`, or `null` when nothing is derived), `can_act` (`null` for `unknown` and for no
state), `says` (the coordinator's sentence), and `until_ms`, `error` or `waiting_on` for the state
that has one. A session of this box adds `ctx` (`{"resident","window"}`, the store's last
measurement) and `at_wall`, the daemon's own headroom rule over it.

An id no seat answers to is `404` `no_seat`, naming the list that would have shown it. A seat on
another box whose board this store does not hold is `404` `no_board`, naming the box. A dark
coordinator is `503` `room_unreachable`, as on the rooms routes, and every seat route is the
owner's alone (`403` `not_owner`).

```json
{"seats":[{"id":"lab2x1/cc-2e4a9c1b","name":"cc@lab2x1","kind":"cc-seat","box":"lab2x1",
"live":true,"who":"cc@lab2x1 · building the parser","open_rows":[{"content":"review the
routes","status":"pending","by":"operator","when":null,"needs":[]}],
"last_activity_ms":null}]}
```

`GET /v1/seats/lab2x1/cc-2e4a9c1b/todos` answers `{"seat":"lab2x1/cc-2e4a9c1b","rows":[…]}`,
and `POST /v1/seats/lab2x1/cc-2e4a9c1b/messages` with `{"text":"the gate is green"}` answers
`201 {"seq":413}`.

## Claude Code sessions

Claude Code's own transcripts on this box (`~/.claude/projects/<project>/<id>.jsonl`, or
`$CLAUDE_PROJECTS_DIR`) are a session kind of their own, `claude-code`, under their own routes so a
client that does not know the kind never lists one. Read-only: nothing here writes a transcript or
starts `claude`. Owner-only like every session route.

| route | what it answers |
|---|---|
| `GET /v1/claude-code/sessions` | `{"sessions":[…]}`, newest first, each `{"kind":"claude-code","id","model_id","host","title","first","cwd","project","git_branch","model","version","bytes","last_activity_ms","live"}`. `title` is Claude Code's own, else the first operator line. A box without Claude Code lists nothing. |
| `GET /v1/claude-code/sessions/{id}/history?limit=&before=` | `{"items","before","end","total_bytes"}`. `items` has the shape of `/v1/sessions/{model}/history`. `seq` is the line's byte offset plus the row's index in the line, `before` the offset to ask with for the next older page (`null` at the top), `end` the offset after the last complete line. |
| `GET /v1/claude-code/sessions/{id}/events?since=` | SSE from `since` (default `end` now): `event: items` `{"items","end"}` as complete lines land, `event: state` `{"live","end"}` first and when `live` flips, a keepalive comment every 15 s. |

`live` is true when a `claude` process holds the session right now: Claude Code's own registry
(`claude agents --json --all`) names it with a live pid or unfinished background work, or a process
of this uid carries `CLAUDE_CODE_SESSION_ID=<id>` and descends from `claude`. `last_activity_ms` is
the file's mtime, which an idle CLI also moves, so it orders the list and says nothing about `live`. Thinking rows are left out, as in letibot
history. Credential-shaped words (`sk-ant-…`, `ghp_…`, `Bearer …`, private key blocks) are served
as `[redacted]`. An id that is not a uuid is `400 bad_id`, an unknown one `404 no_session`.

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
endpoints:
  custom:
    - name: "letibot"
      apiKey: "user_provided"
      baseURL: "http://192.168.1.163:8792/v1"
      # Fork field: the key dialog links the account by device code (`/login chat <code>`).
      letibotPairing: true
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
never sees the account, only the token's label. `letibotPairing: true` on the endpoint (a fork
field) puts a **Link letibot** button in LibreChat's key dialog: the server calls `/v1/pair/start`
from that endpoint's `baseURL`, shows the code, polls `/v1/pair/poll`, and stores the approved
token as that LibreChat account's own key for the endpoint. `models.fetch: true` is what turns the model
picker into the exposed-session picker: each `GET /v1/models` entry is one session with
`/remote-control on`. `titleConvo: false` and `summarize: false` keep LibreChat from making its
own model calls against `/v1/chat/completions`; the session's title and history stay the
session's. In the letibot LibreChat fork a card block also draws its numbered options as buttons
under the message; a click sends the option's number as the next message, and an `allow_always`
choice carries the rule it writes.

A session's waiting cards are posted by head-api to `POST /api/letibot/notify`, authenticated with
the shared secret in `Authorization: Bearer $LETIBOT_NOTIFY_TOKEN`. LibreChat maps the token label
to its account with `LETIBOT_NOTIFY_USERS=label:userId,label:userId`, finds that account's most
recent conversation with the session on `LETIBOT_NOTIFY_ENDPOINT` (default `letibot`) by model id,
session id or the short `…last8@box` id, or creates one titled with the session's name. The card
markdown is saved as an assistant message (the same block the completion stream would carry, so
the buttons render), the conversation is stamped unread as for a real reply, and the message is
published on the conversation's live events. A `resolved` notice edits that message to add
`_(answered in a terminal head)_` (or `_(this card is no longer open)_`) and the client disables
its buttons. The next message in the chat answers the card through the ordinary head-api path.

## Tests

- `crates/bridge/tests/head_api.rs`: wrong/missing token 401; `/v1/models` lists only
  `/remote-control on` sessions; a completion sends only the last user message and streams
  text/reasoning/tool lines in order then `[DONE]`; a disconnect leaves the turn running;
  `/stop` interrupts; `POST /v1/sessions/{model}/interrupt` stops the turn for any token that
  may chat and the completion following it ends on `_Stopped._`; a card streams numbered
  options and the next message answers it (a choice and the `Reply…` free row); `allow_always`
  is listed with its rule and answered with an optional `pattern`; the `/remote-control` toggle
  survives a daemon restart; `POST /v1/sessions` opens a session for an owner through the
  `leticode_start` chain (idle or with its first prompt, exposed and addressable at once) and
  refuses a folder or host off the lists, a non-owner, and what the chain refuses; pairing start/poll/approve/expire/reuse/deny/cancel, the live
  token-file reload and revoke, the operator secret and the start rate limit; `GET
  /v1/sessions/{model}/status` answers `state`/`llm`/`mode`/`ctx`/`turn_id`/`notice` for a live
  session and says `stopped` for a stored one, `GET …/modes` lists the three points and says where
  the session stands, both owner-only; a trouble published mid-turn rides the completion as one
  `letibot-notice` fence without ending it and never reaches the model's next read, and a limit
  park stands in `status` until its lift takes it down; a room message injected while a chat follows
  rides the stream as one `event: row` notice item with `of: "room"` and its `messages`, the same
  item `GET …/history` replays, and a prompt another head sends into the running turn rides it as a
  `role: "user"` row (`a_notice_injected_while_a_client_follows_rides_the_stream_as_a_row`,
  `a_prompt_another_head_sends_rides_the_stream_as_a_user_row`); `"delivery": "steer"` joins the running
  turn (the marker rides its second round, no third turn opens) and opens the stream with one
  `letibot-delivery` fence naming that turn, the default `queue` waits and runs as its own turn,
  an idle steer writes no fence, `GET …/queue` lists a waiting row and `DELETE …/queue/{id}`
  takes it back before its turn (and is `404` `not_queued` after it started), both owner-only,
  and an unknown lane word or a lane on a follow is a `400` that sends nothing.
  park stands in `status` until its lift takes it down.
- the same file, against a room coordinator of its own on a temp socket (never the box's live
  room): `GET /v1/rooms` lists the host room with its `members`, `last_seq` and `unread`;
  `GET /v1/rooms/host/messages` reads the lines another seat said; `POST …/messages` says one as
  the operator (`author` and `kind` both `operator`) and answers its `seq`; a line over the room's
  cap comes back as the room's own `chat_too_long` code and sentence with nothing said; an unknown
  room is `404` and a coordinator nobody can reach is `503`, never an empty list; the `events`
  stream delivers a session's line and the operator's own posted one; every room route is `403
  not_owner` to a token without the `owner` marker.
- the seats routes against the same coordinator: `GET /v1/seats` lists a session seat and a Claude
  Code seat with their printed handles, kinds, liveness and open rows, and `?all=1` adds a stored
  subagent with its parent named; `GET …/todos` reads the seat's board (finished rows only with
  `?all=1`); `POST …/messages` reaches the seat's channel and the seat's own DM back is in the
  same thread, which is the `dm` room filtered to the seat (`a_seats_dm_thread_and_the_dm_room_read_one_history`);
  `POST …/todos/answer` answers the row's question by the act and never by chat text, through the
  daemon on a session seat and in the store a cc seat's bridge adopts, idempotently;
  `PATCH …/todos` completes the operator's own row and refuses a model's; `GET /v1/seats/events`
  carries the DM and a board that moved; every seat route is
  `403 not_owner`, an unknown seat `404 no_seat`, a seat whose board is on another box `404
  no_board`, and a dark coordinator `503 room_unreachable`.
- `crates/bridge/src/head_api/rooms.rs` unit tests: the `kind` word list and the refusal that
  names what fits, and which room refusal is a 404, which a 400 and which a 503.
- `crates/bridge/src/head_api/notices.rs` unit tests: the sentence each line and each note is
  said in (the log's, not the chat's), the level that makes a line stand and a note a remark, the
  chat's notice list compared with the shared model's standing lines event by event, and the
  fence's shape.
- `crates/bridge/src/head_api.rs` unit tests: token-file parsing and auth (with the optional
  date), the pairing state machine, the token book's reload, card moves and the `Reply…` row,
  `allow_always` with its rule, the notify flags, secret-file mode, backoff and no secret in a refusal.
- `crates/harnessd/src/harness/tests/login_chat.rs`: `/login chat [CODE|deny CODE]` and
  `/logout chat LABEL` against a stub head API: lookup then approve, deny, list, revoke, the
  operator-only refusal, the missing-server sentence and the busy-turn gate.
- `crates/bridge/tests/head_api_hub.rs`: a hub over a second in-process head-api merges lists,
  proxies a completion, history, stop, wake and a secret card, and serves a down box's last list
  as stopped and unreachable with prompts `503 box_unreachable`.
- `crates/tui/src/app/tests/link_chat.rs`: the `/login chat CODE` confirmation card (y/enter,
  n, esc) and the lines that travel to the daemon.
- `crates/tui/src/app/tests/statusrow.rs`: `remote_control_on_draws_a_mark_on_the_status_row`.
- `crates/tokencore/src/store/tests.rs`: the flag's row and its default off.
