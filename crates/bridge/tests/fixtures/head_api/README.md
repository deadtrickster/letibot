# head-api goldens - the contract LibreChat's staging mock replays

These files are what `letibot-mcp head-api` really answered in `crates/bridge/tests/head_api.rs`, with the volatile parts replaced by placeholders. The LibreChat staging mock replays them
verbatim, and a change here is a change to teach there: the test that writes a file fails on the
next byte that differs.

Rules the set pins:

- Every card says whose it is: `"owner": "session"` for one this session raised, `"owner": "board"`
  with `seat` (how `room_who` prints the asking seat: its nick, else its title, else its short id,
  then `@box` - asked of the room once per seat a minute), `seat_id` (the raw seat id its board is
  keyed by) and `board_row` (its row's title) for a board question relayed onto the session
  (`relay-ask:`, `seat-ask:`). Without the room's answer `seat` is the id drawn short at its box
  (`…456789ab@lab2x1`), never the raw id; the raw id is in `seat_id` and in the daemon's own
  `because` sentence, nowhere else.
- Only an own card is written into a completion's text, as one `letibot-card` fence that ends the
  stream there. A board question raised mid-turn never enters the text: the stream carries on.
- `GET /v1/cards` lists both kinds. `POST /v1/cards/answer` answers both, by the card's `req_id`.
- A value ask - `sudo`'s password, an `ssh` passphrase, a key `letibot-secret` was asked for
  by name - is listed too, as `kind: "sudo"` or `"secret"` with `"masked": true`, `"choices": []`,
  `"free_reply": false`, `"owner": "session"` and `deadline_ms` (when the helper gives up), plus
  `waiting` and, when the ask carried them, `key`, `keep_ms`, `host`, `for_what`. `text`, a plain
  value shown unmasked, is a dock kind head-api has no ask for, so `masked` is never said false.
  No row ever carries a value: `POST /v1/cards/secret` takes `{"model","req_id","value"}` (or
  `"refuse": true`), answers `{"accepted":bool}` - false when the helper had given up - `404`
  `stale` when the card is no longer open, and `400` for a body that sends both, neither, or a value
  over 1024 bytes (`value_too_long`). `POST /v1/cards/answer` on a value card is `400`
  `use_secret_route`.
- `POST /v1/cards/answer` says `"follow": true` only for an own card whose turn is still running;
  a follow-on completion (`letibot.follow`) streams that turn from now on and ends at its next own
  card.
- The completion stream carries the record's `notice` and `user` rows as additive `event: row` SSE
  events beside the `data:` chunks, each `data` one item of the history shape (`{seq,role,text,ts,
  turn_id}`, a notice adding `of` and `messages`, the row that opened a wake turn adding `wake: true` -
  see the history rule below). The prompt the completion itself sent is not
  echoed; a prompt another head sends and a notice injected mid-turn are (`docs/remote-control.md`,
  Rows beside the chunks).
- An own permission card lists its `allow_always` rung as a normal choice with `"kind": "allow_always"`
  and `"rule"` (the glob its label backticks), and carries no `allow_always_hidden`. A board card
  keeps `allow_always_hidden: true` and never offers the rung.
- `POST /v1/cards/answer` accepts `pattern` only on an own card's `allow_always` choice: the trimmed
  glob becomes the rule (absent or empty takes the choice's `rule`). A `pattern` on any other
  choice is 400 `{"error":"pattern_not_allowed"}`.
- The notify push carries both, the card and its resolution, with the same `owner`/`seat`/
  `seat_id`.
- A chat message answers nothing.
- A tool fence whose call changed a file carries `edits`: one entry per file, each with `path`,
  `created`, `added`, `removed`, `truncated` and `hunks`, and every line of a hunk with `op` one of
  `context`, `add`, `del` plus the 1-based line it sits at on each side (`null` on the side that has
  none). The key is absent when the call changed no file. `added`/`removed` are the whole change's
  even when `truncated` says the hunks are not.
- A turn that changed files ends with ONE `letibot-files` fence after its last text:
  `{"version":1,"files":[{"path","added","removed","created"}]}`, each file once with the counts its
  card showed. A turn that changed nothing writes no fence and no tool fence carries `edits`.
- `GET /v1/sessions`, `/v1/hosts` and `/v1/folders` are owner-only: a valid non-owner token is
  `403` `{"error":{"code":"not_owner",...}}`. A session the daemon does not hold is `stopped`
  and `live: false`; rows are newest activity first. The panel's own filter is the store's:
  by default `/v1/sessions` lists only the top-level sessions with `/remote-control` on, live or
  stopped - a session nobody exposed, a subagent and a shadow are not rows - and `?all=1` is the
  old answer, every row the head can see (still no subagent). Every row carries `held`, additive
  and `null` on a row a wake can act on; it is `{"box","head","pid","since_ms"}` only when
  another live process holds the session and its own daemon does not answer with it, which is
  exactly when a wake answers `409` `held_elsewhere` (the mock seeds such a row as held rather
  than waiting for the tap to fail). No fence or protocol number moved for it. Every row also
  carries `board_cards` (additive): how many of `open_cards` are board questions relayed onto the
  session from another seat's or session's board. `state` is `asking` only while one of the
  session's OWN cards waits; a relayed question never makes it `asking`, so the mock must not
  draw a session as blocked on another seat's answer.
- `POST /v1/sessions/<id>/wake {"model"?: "<name>"}` is owner-only like those lists, and wakes a
  stored session: its folder's daemon is started on the id when down, the session resumed when an
  up daemon holds none of it, then `/remote-control on` and, when asked, the model moved (resolved
  first, so a word this box cannot answer to is `400` `invalid_model` and wakes nothing). A session
  the store does not hold is `404` `not_in_store`, one another live process holds is `409`
  `held_elsewhere`, and anything else is `502` `wake_failed`. A wake whose daemon is answering and
  still working through the resume is `202 {"waking":true,"session":<id>,"message":…}` - a wait,
  not a failure: the bound is `WAKE_PATIENCE`, 180 s, the resume's own.
- `GET /v1/models` lists every session the store exposes, daemon or none, and says which is which
  with `state`: `"running"` for one a daemon answers with, `"stopped"` for one on disk only.
  The key is additive - a client that ignores it lists the model exactly as it did - and an archived
  session is on no list at all.
- A chat message addressed to a stopped session wakes it when the token is the owner's, and the
  stream opens with one notice of its own before the answer: `code: session_woken`, `level: info`,
  `since_ms` the wake's own wait (the sentence carries no number, so it replays). A non-owner token
  is `404` `session_stopped` and starts nothing; a wake still resuming is `503` `session_waking`;
  one whose daemon cannot come up is `502` `wake_failed`.
- `POST /v1/sessions {"folder","host","model"?,"mode"?,"prompt"?}` is owner-only like those
  lists, and opens a NEW session through the chain `leticode_start` runs. `folder` must be one of
  `GET /v1/folders` and `host` one of `GET /v1/hosts`, or the answer is `400` `unknown_folder` /
  `unknown_host` and nothing is started. `201` is the row `GET /v1/sessions` spells for the new
  session - live, `remote_control: true`, `model_id` its short id until it is titled. A start the
  chain refuses - an unknown mode, a host whose daemon holds the folder elsewhere, `allow-all`
  with no person's head to confirm on - is `502` `start_failed` with the chain's own sentence.
  `{"package","folder","brief","host"?,"model"?,"mode"?}` starts it in a worktree of its own, and the
  row then also carries `package`, `worktree`, `branch`, `base_sha` and `base_from`. A folder in no
  repository is `400` `not_a_repository`.
- `GET /v1/projects` and `GET /v1/projects/{name}` are owner-only. Sessions rows carry an
  additive `project`, `/v1/seats` rows `project` and `/v1/rooms/who` rows `project_name` (their
  `project` already holds the room key): the registry name, an auto-project label, or `null`. A
  name a session was listed under before a rename (`title@box`, or the bare title) keeps resolving
  to that session on every route; rows show the current title.
- The Stop button is `POST /v1/sessions/<model>/interrupt`, open to every valid token: `202`
  `{"interrupting":true,"turn_id":...}` when a turn was running, `200 {"interrupting":false}`
  when idle, `404` for an unknown model. A completion following the interrupted turn ends on one
  `_Stopped._` line; an aborted stream is still only a detach.
- A verb is explicit, never parsed out of a chat message: `GET /v1/sessions/{model}/verbs`
  lists what a chat may run and `POST /v1/sessions/{model}/verb` runs one line of it, both
  owner-only. The daemon's own reply comes back as `text`; a verb it knows and a chat may not run
  is `400 verb_not_allowed`, a word nobody knows `400 unknown_verb`.
- `GET /v1/sessions/{model}/status` and `GET /v1/sessions/{model}/modes` are owner-only like the
  lists: `status` answers the facts a chip bar draws (`state`, `board_cards`, `llm`, `mode`, `ctx`,
  `turn_id`, `notice`, `priority`), and `stopped` for a session the store holds and no daemon answers
  with; `board_cards` is the relayed count the session rows carry, and `state` is `asking` only for
  the session's own cards, as on the rows;
  `modes` lists the three points a chat has words for and says where this session stands.
- The box's rooms are owner-only too, and they answer for the BOX rather than a session: `GET
  /v1/rooms` lists `{"room","members","last_seq","unread","kind","project","label","last_ts"}` rows
  (`archived_ms` when archived, `unread_since_read` and `read_seq` for each room a `read=<room>:<seq>,…` or stored
  mark names), `GET /v1/rooms/who[?all=1]` lists the live seats as `{"you","seats":[…]}`, each row
  carrying the same fold verdicts `GET /v1/seats` spells - `infra`, `gone`, `package`,
  `children_count`, and `parent` where this box's tree names one - and the default list dropping the
  room's own infrastructure and a seat nobody has heard from for a day the way the room's `who` does,
  while `?all=1` answers those rows too, `GET /v1/rooms/{room}/messages`
  answers `{"messages":[…],"last_seq"}` with each row `{"seq","ts","author","kind","to","thread",
  "text","say"}` (`kind` is the AUTHOR's seat, `say` the line's own kind), and `POST /v1/rooms/{room}/messages` says the line **as
  the operator** - `author` and `kind` are `operator`, whatever the body says - answering `201
  {"seq"}`. What the room refuses is passed through as `400` with the room's own code and its own
  sentence; a room no derivation would have written is `404` `unknown_chat_room`, a word `kind` does
  not name is `400` `invalid_kind`, and no coordinator at the socket is `503` `room_unreachable`.
  Reading moves no cursor: the room's `unread` does not fall because a chat looked.
- `GET /v1/rooms/ref?ref=%2312171` answers a `#<seq>` — the line's own row lifted to the top level
  with `ref`, `host`, `root`, `excerpt` (the first line, at most 160 characters, `…` when cut) and
  `url` written in, and `thread` as the thread's rows oldest first. Where a room read's row carries
  `thread` as the root's seq, here `root` is that seq and `thread` is the rows: the answer is an
  anchor with its thread, not a row in one. A number this box never issued is `404` `unknown_ref`, a
  ref naming another box is `404` `ref_other_box` naming the box and the door to ask it at, a `ref`
  that is not a ref is `400` `invalid_ref` before a frame is sent, and a line whose room this reader
  is not one of the ends of is `403` `not_visible_to_you` with nothing said about it. Also a read:
  the `unread` above does not fall because a page resolved a number.
- The seats are the owner's alone too, and answer for the coordinator's whole roster: `GET /v1/seats`
  lists `{"seats":[…]}` with each row `{"id","name","kind","box","live","who","open_rows",
  "last_activity_ms","stale"}` - the stable seat id, the printed `name@box` handle, `cc-seat` or
  `session`, the box, whether the coordinator holds its connection, the `who` line, the open board
  rows (`null` for a seat on another box), when it was last active, and `stale` (not connected, board
  last written over 3 days ago). Each board row carries `changed_ms`, when its status or waits last
  changed. Every row also carries `infra` (the room's own session - `s-room-<box>`, or an agent it
  dials in for a tag), `children_count` (how many sessions it started) and `gone` (nothing heard of
  it for 24 h and not in a turn); `parent` - the starter's seat id, spelled like `id` - only where
  there is one, and `operator_cards` only where the seat sits on at least one. The default list
  drops `infra: true` and `gone: true`; `?all=1` answers the whole roster and adds the local store's
  subagent sessions (`"subagent": true`, the parent named in `who`, `parent` its seat id). A seat
  that never announced its own name is called by the tree it works in before its title and before
  the id's tail. `GET /v1/seats/{id}/todos` answers
  `{"seat","rows","updated_ms","stale"}` from this store's board for that seat, finished rows only
  with `?all=1`; a `job` or `pid` wait carries `state` (`running`, `ended`, `unknown`) and, when
  recorded, `exit_code` and `detail`;
  `GET /v1/seats/{id}/messages` is the operator's DM thread with that seat - the `dm` room
  filtered to the seat, one history with `GET /v1/rooms/dm/messages` - `POST` says one as the
  operator; `POST /v1/seats/{id}/todos/answer {"content","question","choice"|"text"|"abstain"}`
  answers the question a board row waits on, by the act on that row and never by chat text, answering
  `200 {"seat","content","question","answered":true,"already","reply"}` (`already: true` and
  nothing written on a repeat); `PATCH /v1/seats/{id}/todos {"content","status"}` moves one of
  the operator's own rows and answers `202 {"accepted":true,"changed",…}` (`403 not_yours` on a
  model's row, `404 no_row`, `409 no_question` on the answer); `GET /v1/seats/events` is an SSE stream of `message` (a DM) and `board` (a board that
  moved, polled every second). An id no seat answers to is `404` `no_seat`, a seat whose board is on
  another box `404` `no_board`, a dark coordinator `503` `room_unreachable`. The test coordinator
  pins its seat host to `lab2x1` and writes the same name into the data dir's `seat-host`, so a seat
  id in a golden is the same string on every box.
- `GET /v1/sessions/{model}/children` and
  `GET /v1/sessions/{model}/children/{child}/transcript` are owner-only like those lists, and read
  a session's subagents the way the TUI's subagent pane folds them - the same `is_child_of` rule
  over the same session list, so a fork, a shadow and a queue review are not children here either.
  A child is `{id, title, state, model, started_ms, last_message_preview}` and its `state` is one
  of `running`, `done`, `stopped mid-turn`, `idle`, `stopped`. The transcript is one page of that
  child's rows rendered the way the completion stream renders them - a call is the same
  `letibot-tool` fence, from the one builder the stream and the history replay use - the newest
  `limit` (50, at most 200) rows below `?before`, each with the `i` it has
  in the transcript, so a kind the page does not draw is a hole the cursor walks over and never a
  renumbering. `next_before` is the cursor that reads on and `dropped` how many rows of the
  transcript the read no longer carries; `?reasoning=1` adds the thinking rows, which are left out
  by default. A child of another session is `404` `no_child`, never somebody else's transcript.
- `GET`, `POST` and `PATCH /v1/sessions/{model}/todos` are the board Ctrl-T draws, read and written
  through the daemon's own two doors: the read answers every row with its `status`, the author `by`
  and the `needs` it waits on; `POST {"content","status"?}` adds a row to the OPERATOR's half and
  `PATCH {"content","status"}` moves the state of a row a chat wrote. Both writes are
  `202 {"accepted":true,…}` - the row lands when the daemon takes it, and `GET` is how it is read
  back. A row the model wrote is the model's: `403` `not_yours`. Words no row carries are not a row
  and not an invitation to add one (`404` `no_row`); words the board already holds are `409`
  `already_there`; no content is `400` `no_content` and a state outside the five words is `400`
  `bad_status`. A daemon that takes the write and never answers for it is `504` `no_answer`.
- The lines a chat is told about are the TUI's, off the one model both heads draw from
  (`letibot_sessionlog::notice`): a waiting row, a limit line and a retry row stand and lift on the
  same events, in the same order, on a screen and in a chat. A standing line is what `status`
  answers as `notice` until it comes down; a note beside the conversation (`provider_quota`,
  `provider_back`, a skipped name) is said once and stands on no line. A provider trouble published
  mid-turn rides the completion as one `letibot-notice` fence, on its own paragraph, and never ends
  the stream; it never reaches the model's next read. A limit park is what `status` answers as
  `notice` until a turn that ends after it closes the line, and a name the ladder skipped is said
  once and leaves the standing line standing. The notice carries an additive `id` (`code@ts`): the
  same event keeps it across polls, so a chat dismisses the notice by `id` and keeps it dismissed
  until a different `id` arrives (a new line, or a recovery offer) - the server keeps no dismissal
  state. A provider that answers again - a request here, or a probe or request in another session
  on the same door - lifts the standing line with `info`, code `provider_answered`. A completion that gets no reply before its
  first-token deadline ends with one `letibot-notice` fence of its own (`code: completion_no_reply`)
  instead of a 502: the text says whether the turn started and what `status` says holds the
  session. A completion whose turn outlives the stream's deadline ends the same way, with an
  `info` notice `code: turn_continues` saying the session is still working and an additive
  `follow: {"method":"POST","path":"/v1/chat/completions","body":{"stream":true,"letibot":
  {"follow":true}}}` naming how a chat re-follows the running turn; `finish_reason: "stop"` and
  `[DONE]` close it, never an error. The stream binds to the turn its prompt started or joined by
  the words it sent, whatever speaker the daemon recorded - a chat head an older daemon classifies
  as a peer signs the row.
- A tool fence (`version: 2`) is a PREVIEW: `args` is the object the model sent while its whole raw
  text is JSON and fits 2000 characters, and that text bounded as a string when it does not (a cut
  call is never half an object), with `args_bytes` and `args_truncated` saying what it weighed and
  whether it was cut. `output` is the first 4000 characters of the row's payload; `output_bytes` is
  what the whole output weighed, and `output_truncated` is true when the fence cut the preview **or**
  when the row is itself a seam of a spilled result; `spill` (the 16-hex locator) is said only when
  there is one. `edits` carries the file diffs a chat card draws and is left out for a call that
  changed no file. `label` is the tool's human words and `server` the MCP server it was mounted
  from, both from the one table the TUI reads. Every v1 key keeps its meaning.
- `GET /v1/sessions/{model}/tool/{call_id}` is the other half of that preview, owner-only like every
  route under `/v1/sessions/`: the whole arguments and the whole output, read from the session's own
  rows, with `full` saying whether `output` really is the whole thing. A spilled output is read out of
  the project's spill directory by the 16-hex name the row's seam carries; when that file is gone the
  route answers with the row's own text and `full: false`, still naming the size the seam gives. A
  call id the session does not hold is `404` `no_call` (another session's call id is not this one's
  to hand out), a model no exposed session answers to is `404` `no_session`, and a daemon that will
  not answer the read is `502` `no_daemon`.
- A chat message names its lane: `"delivery": "steer"` joins the running turn at its next step
  boundary, `"queue"` - the default, and what an absent field means - waits behind it. A word
  outside the two is `400` `unknown_delivery` and sends nothing; `delivery` on a follow completion
  is `400` `delivery_needs_prompt`. A steer that joined a turn opens its stream with one
  `letibot-delivery` fence naming that turn; a steer on an idle session joined nothing, so it
  writes no fence and reads as a plain completion.
- `GET /v1/sessions/{model}/queue` is owner-only like the lists: the prompts waiting for their
  turn, in order, each `{"id","text_preview","ts"}` - the preview one folded line inside 120
  characters. A row whose turn started is not in the list. `DELETE /v1/sessions/{model}/queue/{id}`
  takes that row back: `200 {"withdrawn":"<id>"}` while it waits, `404` `not_queued` when its turn
  started, it was taken back, or it was never queued here. A withdrawn row never reaches the
  model; the completion that queued it closes on its first-token patience with a `letibot-notice`
  saying the prompt has not started a turn.
- `GET`/`PUT`/`DELETE /v1/sessions/{model}/selection` (S13) is the selection every head of the
  session shares: `{"v":1,"rev","entries","attached"}` (`selection-200.json`). A container is the
  TUI's `{"message":<item id>,"part":0,"block":<diagram fence index>}` plus `fence`, the sha256 of
  the diagram's trimmed source; a `PUT` may name a container as `{"fence"}` alone. A stale `rev` is
  `409 {"error":"stale_rev",…stored}`, an undrawn digest `422 unknown_fence`, an old daemon `501
  selection_unsupported`. A write another head made is pushed as `{"type":"selection","rev","by",…}`.
- A chat that opens a session it did not start replays it from `GET /v1/sessions/{model}/history`
  (P13): exactly `{"items": […], "before": <cursor|null>, "total": <rows>}`, the newest rows and the
  items inside a page oldest first. An item is `{"seq", "role", "text", "ts", "turn_id"}` with `role`
  one of `user`, `assistant`, `tool`, `notice`, `card`, and `text` the markdown the live stream
  sends: a tool row is the tool fence above, built by the same call on the same row, so its bytes -
  `version: 2`, `args`, `edits`, `label` and all - are the ones the stream sent for that call; a
  question is the same `letibot-card` fence with `settled: true` and the answer in `note`. The ask's
  own tool row and the operator's answer row are that card's and not two more messages, and the kinds
  a chat does not draw are not items (`docs/remote-control.md`, the history route). `turn_id` names
  the turn a row belongs to, `<transcript id>#<seq of the row that opened it>`: the operator's
  prompt, or - a WAKE - an agent's or a peer's row (a `[meanwhile]` batch, a room message, a
  `[restart]`/`[reseat]` notice) that follows a finished answer or a restart or reseat row. Only that
  wake row's item carries `"wake": true`; a delivery inside a running turn keeps the current turn.
  A chat groups rows into messages by `turn_id`, so every wake turn is its own message: a mock that
  gives three wakes one turn id merges them, which is the bug this key fixes. Additive: no fence or
  protocol number moved. The kinds a chat has no line for - reasoning, an assistant row carrying only
  calls, anything this build does not read - are not replayed at all. `total` counts every row,
  including those that render as nothing. Owner-only: a non-owner token is `403` `not_owner`.
- A call that made something a person can look at puts ONE `letibot-media` fence right after its own
  tool fence: `{"version":1,"call_id":"…","items":[{"id","kind","mime","name","bytes","width?",
  "height?"}]}`, `kind` one of `image`, `model`, `video`, `file`. It carries **no byte** of the media
  and no path: `name` is the file's last component. An item is the bytes the row carries in its own
  `media` (a picture or a PDF), or - when the row carries none - the file the call's ARGUMENTS name
  whose extension is one of the media kinds; a model or a video is never in the row's `media`, so for
  those two the path in the arguments is all the session keeps. `bytes` is absent when it could not be
  measured, and `width`/`height` are a picture's pixels only. A name whose extension is none of them
  makes no fence at all, and a call that did not end `ok` makes none. Additive keys: `blob`, the
  content id of the bytes when they are in the box's blob store; `poster` and `duration_ms` for a
  video; `available`, always present, whether the route can answer the bytes now.
- `GET /v1/sessions/{model}/media/{id}` answers the bytes one media fence names, owner-only like every
  route under `/v1/sessions/`: the file as it is, with the item's own `Content-Type`, `Content-Length`,
  `Cache-Control: no-store` and an `inline` `Content-Disposition` carrying its name - so it is the one
  answer that is not JSON, and no golden can hold it. `id` is `m-` and a hash of the session, the call
  and the slot, never a path. A file is read from the session's workspace: one that resolves outside it
  is `403` `outside_workspace` and is not read at all, one that is gone is `404` `no_media`, one over
  **64 MiB** is `413` `too_large` naming both numbers (the cap is the file's size at that moment, not
  what the fence measured), and an id the session's rows hold no media for is `404` `no_media`. An
  item whose bytes are a blob is answered as `…/blobs/{blob}` answers it.
- `GET`/`HEAD /v1/sessions/{model}/blobs/{id}` answers one blob the session's rows name, by its
  64-hex content id: `Content-Type`, `Content-Length`, `ETag: "<id>"`, `Accept-Ranges: bytes`,
  `Cache-Control: private, max-age=31536000, immutable`, and `Content-Disposition` when a name is
  known. One `Range` (`bytes=a-b`, `a-`, `-n`) is `206` with `Content-Range`; any other or past the
  end is `416` with `Content-Range: bytes */<size>`; a matching `If-None-Match` is `304`. An id no
  row of this session names is `404` `no_media`; a blob the store deleted is `404` `blob_gone`; one
  still on another host is `503` `blob_on_host` naming the host. Both this route and `…/media/{id}`
  need `media:read`: a token line ending `scope=a,b` without it is `403` `insufficient_scope`, and a
  line with no `scope=` keeps every scope.
- `POST /v1/sessions/{model}/blobs` puts the raw body (up to 64 MiB, optional `X-Filename`) in the
  box's store and answers `201` `{"id","mime","bytes","kind"}`, the mime sniffed from the bytes. The
  blob is readable through the route above once a row of the session names it.
- A session's own two settings are owner-only too. `GET /v1/sessions/{model}/models` lists
  the picker as the rows this box can take, always with exactly one `"current": true`; `window` is
  the catalogue's count or `null`. `POST …/model` answers `{"current":…, "applies":…}`, where
  `applies` is the moment the switch took (`now`, or the moment the daemon parked it for); a door
  this box cannot take is `400 unknown_model`, a `when` that names no moment `400 bad_when`, and a
  door whose window cannot hold the conversation, when no door could fold it to fit,
  `409 window_too_small` with `resident` and `window` beside the message. `POST …/mode` answers `{"mode": …}` with the point as the daemon's row
  spells it, `400 unknown_mode` for a word that names none, and `202 {"pending_card": …}` for
  `allow-all` - which this server may not grant on a program's word, only ask. The dock
  lists that ask as a `"kind": "mode"` card of this session's, and answering it from the dock is the
  daemon's refusal, because a `remote` head cannot give a person's consent.
- Which of the box's two llama-server queues a session's model requests claim is a person's setting
  and a page's fact. `POST /v1/sessions/{model}/visibility` with `{"visible":true|false}` says
  whether somebody is looking at the conversation right now - the word is required, and a body without
  a boolean `visible` is `400 no_visible` - and answers `200 {"visible":<the word said>}`: the frame
  is the whole request and nothing is read back. The daemon keeps the clock: the front queue while a
  person can see the session and 120 s after the last positive sign, the batch queue otherwise, and
  `visible: false` does not move the clock. `/priority interactive|background|auto`, through the verb
  route, is the operator's word over that reading and is kept on the session's own row, so `status`
  answers it as `priority: {"set": …, "effective": …}` - `set` the setting word (`interactive`,
  `background`, `auto`) and `effective` the word the request carries (`interactive`, or `batch` for a
  `background` setting), `null` under `auto`, when the claim is the daemon's and not this server's to
  state.

## Files

| file | produced by |
|---|---|
| `completion-own-question.sse` | `POST /v1/chat/completions` (stream): the session raises its own question mid-turn. The card - fence, then the markdown fallback - is ONE content delta; then `finish_reason: "stop"`, `[DONE]`. Nothing after the card. |
| `completion-board-seat-ask.sse` | the same, with a board `seat-ask:` question raised onto the session mid-turn: no card in the text, the stream carries on to the turn's reply. |
| `completion-follow-after-answer.sse` | `POST /v1/chat/completions` with `"letibot": {"follow": true}` after an own card was answered mid-turn: no prompt, the rest of the running turn, then `finish_reason: "stop"`, `[DONE]`. |
| `completion-edit-diff.sse` | A turn that edits a file: its `letibot-tool` fence carries the change as `edits` - one hunk, each line with the number it has in the file - and the message ends with the `letibot-files` fence naming the file and its `+2 -1`. |
| `completion-write-new-file.sse` | A turn that creates a file: the diff has no old side (`-0,0 +1,2`), every line is an `add`, and the summary says `created: true`. |
| `completion-follow-idle.sse` | the same follow-on on an idle session: one empty `delta.content`, then `stop`, `[DONE]`. |
| `completion-turn-continues.sse` | a completion whose turn outlives the stream's deadline: the text it had so far, then one `letibot-notice` fence (`level: info`, `code: turn_continues`, the `follow` route), `finish_reason: "stop"`, `[DONE]` - never a 502. |
| `completion-follow-after-timeout.sse` | the follow-on that picks that same turn up: the rest of its text, `finish_reason: "stop"`, `[DONE]`. |
| `cards-list.json` | `GET /v1/cards` with one board question, one own permission and one own question open: all three, oldest first. The board's seat is one the room knows as `letibot`, so `seat` is `letibot@lab2x1`. The own permission's `allow_always` choice carries `kind` and `rule`; only the board card has `allow_always_hidden`. |
| `cards-list-secret.json` | `GET /v1/cards` with one value ask open: `kind: "sudo"`, `masked: true`, no choices, `owner: "session"`, and no value under any key. |
| `cards-secret-200.json` | `POST /v1/cards/secret` with `{"model","req_id","value"}` on an open ask: `{"accepted":true}`, and the program waiting on the helper channel gets exactly that value. |
| `cards-secret-200-late.json` | the same POST after the helper's connection went away while its card stayed open: `{"accepted":false}` - nothing took the value. |
| `cards-secret-404-stale.json` | the same card answered again: `404` `stale`. |
| `cards-secret-400-both.json` | `value` and `refuse: true` in one body: `400`, the ask stays open. |
| `cards-secret-400-neither.json` | a body with neither: `400`, the ask stays open. |
| `cards-secret-400-too-long.json` | a value over 1024 bytes: `400` `value_too_long`, and the reply does not echo what was sent. |
| `cards-secret-400-answer.json` | `POST /v1/cards/answer` on a value card: `400` `use_secret_route`, the card stays open. |
| `cards-answer-400-out-of-range.json` | `POST /v1/cards/answer` with `choice: 9` on a two-choice question: the card stays open. |
| `cards-answer-200.json` | the right choice on an own question mid-turn: the turn carries on, and `follow: true` tells the client to open a follow-on completion. |
| `cards-answer-always-200.json` | `allow_always` with a `pattern` on an own permission card: the trimmed glob becomes the rule. |
| `cards-answer-pattern-400.json` | `pattern` sent with any other choice: 400 `pattern_not_allowed`, the card stays open. |
| `cards-answer-409-stale.json` | the same card answered again: `409`, `error: "stale"` and `code: "card_expired"`. |
| `cards-answer-board-200.json` | the right choice on a board question: the answer lands on the asking seat's row, with `follow: false` (not an own card's turn). |
| `notify-card.json` | the POST body to `/api/letibot/notify` when an own card is raised with no completion attached. |
| `notify-secret-card.json` | the POST body when a value ask opens with no completion attached: the fence is the card, with `kind`, `masked: true` and no options - and no value, in the body or in the fence. |
| `notify-board-card.json` | the same for a board question relayed onto the session, from a seat the room knows as `letibot`. |
| `notify-resolved.json` | the POST body when an own card is answered at a terminal head. |
| `sessions-list.json` | `GET /v1/sessions` for an owner with one live session and one stored session the daemon does not hold. Also the panel's filter: a session with `/remote-control` off and a subagent, present in the store and in no row. |
| `models-stopped.json` | `GET /v1/models` with one live session and one the store exposes with no daemon behind it: both listed, `state` saying `running` and `stopped`, and each carrying the additive `project` its folder is in (`worktree`, the auto label of the world's folder - no registry row names it here). |
| `completion-wake.sse` | `POST /v1/chat/completions` addressed to a stopped session with an owner token: the stream opens with the `session_woken` notice fence, then answers. |
| `chat-stopped-not-owner.json` | the same completion with a valid token not marked `owner`: `404` `session_stopped`, naming the call that would have woken it, nothing started. |
| `hosts.json` | `GET /v1/hosts` for an owner: `local` then every `hosts.toml` name. |
| `folders.json` | `GET /v1/folders` for an owner: distinct workspace roots, newest first, at most 20. |
| `sessions-403-not-owner.json` | `GET /v1/sessions`, and `POST /v1/sessions`, with a valid token not marked `owner`: the same refusal to the byte. |
| `sessions-wake-200.json` | `POST /v1/sessions/<id>/wake` on a stored session: resumed, `/remote-control on`, the row `GET /v1/sessions` spells. |
| `sessions-wake-404.json` | the same for a session id the store does not hold: `not_in_store`. |
| `sessions-start-201.json` | `POST /v1/sessions` with `{"folder":"<workspace>","host":"local"}`: the new session's row as `GET /v1/sessions` spells it - live, idle, `remote_control: true`. |
| `sessions-start-400-folder.json` | the same with a folder `GET /v1/folders` does not list: `unknown_folder`, nothing started. |
| `sessions-start-400-host.json` | the same with a host `GET /v1/hosts` does not list: `unknown_host`, nothing started. |
| `sessions-start-502.json` | the same with a mode this build does not have: `502` `start_failed`, the start chain's own sentence. |
| `sessions-start-502-consent.json` | the same asking for `allow-all`: the daemon's own refusal - no person's head is attached to confirm on - naming the session it opened. |
| `interrupt-202.json` | `POST /v1/sessions/<model>/interrupt` while a turn runs, with a non-owner token: the interrupt was sent and the turn reported its end. |
| `interrupt-200-idle.json` | the same with no turn running, addressed by the session id. |
| `interrupt-404.json` | the same for a model no exposed session answers to. |
| `completion-interrupted.sse` | the completion following the turn when the interrupt arrived: the last content delta is `\n\n_Stopped._`, then `finish_reason: "stop"`, `[DONE]`. |
| `verbs.json` | `GET /v1/sessions/{model}/verbs` for an owner: the verbs a chat may run through the verb route, head-side ones first. |
| `verb-200-compact.json` | `POST /v1/sessions/{model}/verb` with `{"line":"/compact"}`: head-api's own verb, answered with what it asked the daemon for. |
| `verb-200-effort.json` | `POST /v1/sessions/{model}/verb` with `{"line":"/effort"}`: a daemon verb, the daemon's own reply relayed as `text`. |
| `verb-400-not-allowed.json` | the same route with `{"line":"/login chat"}`: a verb the daemon knows and a chat may not run. |
| `status-200.json` | `GET /v1/sessions/{model}/status` for an owner on a live session with no turn running: `idle`, its model and point, `ctx` zeros where nothing is measured yet, `progress: null` because no turn is in flight, and no `last_turn` key at all - the pinned world has no finished turn, and a session with none is said by the key's absence, never by a null or by zeros. |
| `status-stopped.json` | the same for a session the store exposes and no daemon answers with: `stopped`, `ctx` all zeros, and no `last_turn` for the same reason - the figures live in the daemon's turn, not in the store. |
| `progress-tool.json` | the `progress` row of a status read while a `bash` call runs: `tool`, clocked from the call's start, with the call's name and the word the tool fence spells it by. |
| `progress-seat.json` | the row while a round waits for a seat on a full model server (`model_seat_wait`, or the door holding the request for a slot). |
| `progress-prefill.json` | the row while the door reads the prompt: `prefill` with the door's latest frame as it came, `estimated` included. |
| `progress-thinking.json` | the row while reasoning streams. |
| `progress-writing.json` | the row while the answer's text streams. |
| `progress-queued.json` | the row for a chat's own prompt waiting in the session's queue: `queued`, `ahead` the prompts ahead of it with the running turn counted. |
| `modes-200.json` | `GET /v1/sessions/{model}/modes`: the three points narrowest first, each with what it lets through unasked, and `current`. |
| `children-200.json` | `GET /v1/sessions/{model}/children` for an owner whose session spawned one child the daemon no longer holds: the pane's row for it, `state: "done"` because its last row is an answer. |
| `child-transcript-200.json` | `GET /v1/sessions/{model}/children/{child}/transcript`: the child's four rows - the ask, the assistant's call, the `letibot-tool` fence, the answer - each with its `i`, and `next_before: null` because nothing is older. |
| `child-transcript-404.json` | the same route with a child of ANOTHER session: `404` `no_child`, naming where the readable ones are listed. |
| `todos-200.json` | `GET /v1/sessions/{model}/todos` for an owner: the model's row with the edge it waits on, and the operator's row under it. |
| `todos-post-202.json` | `POST /v1/sessions/{model}/todos` with `{"content":"Pin the card dock"}`: accepted, the operator's, `pending` because the body said no state. |
| `todos-patch-403-not-yours.json` | `PATCH` moving the state of the model's row: `not_yours`, and the row stands where the model left it. |
| `completion-trouble.sse` | a completion with a spent account published while it ran: the note's `error` fence sits between two text deltas on its own paragraph, the stall beside it says nothing; `finish_reason: "stop"` and `[DONE]` still close it. |
| `tool-missing-spill-200.json` | `GET /v1/sessions/{model}/tool/{call_id}` on a call whose output spilled and whose spill file is gone: `full: false`, `spill` named, `output_bytes` the size the seam gives, and `output` what the row keeps. |
| `tool-404-no-call.json` | the same route with a call id the session does not hold: `404` `no_call`, and it never says what the call held. |
| `completion-steer.sse` | `POST /v1/chat/completions` with `"delivery": "steer"` while a turn runs: the stream opens with one `letibot-delivery` fence naming the turn it joined (`finish_reason: "stop"`, `[DONE]` close it when that turn ends). |
| `queue-list-200.json` | `GET /v1/sessions/{model}/queue` with one prompt waiting behind the running turn: its row id, one-line preview and `ts`. |
| `queue-withdraw-200.json` | `DELETE /v1/sessions/{model}/queue/{id}` on a row that is still waiting: `{"withdrawn":"<queue_id>"}`, and the row never reaches the model. |
| `queue-withdraw-404.json` | the same DELETE after the row's turn started: `404` `not_queued`, the daemon's own sentence. |
| `rooms-list.json` | `GET /v1/rooms` for an owner with one line in the host room said by a session and nothing read yet: the host room, its `members`, its `last_seq` and its `unread`. |
| `rooms-read.json` | `GET /v1/rooms/host/messages?since=0`: that line as the operator reads it, with the seven keys a chat draws a row from. |
| `rooms-post-201.json` | `POST /v1/rooms/host/messages` with `{"text":…, "kind":"fyi"}`: the `seq` the room gave the line, whose author and kind are `operator`. |
| `rooms-post-400-too-long.json` | the same route with a line over the room's 4000-byte cap: the room's own `chat_too_long` refusal and sentence, and nothing was said. |
| `rooms-read-404.json` | `GET /v1/rooms/nowhere/messages`: the room's own `unknown_chat_room` refusal. |
| `seats-list.json` | `GET /v1/seats` for an owner with a session seat and a Claude Code seat connected, each holding an open board row: both rows with their printed handles, kinds, liveness, open rows and fold keys (`infra`, `children_count`, `gone`). |
| `seats-todos.json` | `GET /v1/seats/{id}/todos` for a cc seat whose board holds one open row and one finished row: the open row only, with its status, author and waits. |
| `seats-messages.json` | `GET /v1/seats/{id}/messages?since=0` after one DM from the chat and one the seat said back: the two lines of that thread, oldest first, and `last_seq`. |
| `history-turn.json` | `GET /v1/sessions/{model}/history` after one turn with a question answered mid-way: prompt, tool row, settled card, reply - the four items those eight rows hold, oldest first, `before` null. The tool row's fence is the one the completion of that turn streamed. |
| `history-page.json` | the same with `?limit=3` over ten rows: the three newest, `before` 7, `total` 10. |
| `history-403-not-owner.json` | the same GET with a valid token not marked `owner`. |
| `completion-tool-media-image.sse` | a turn whose `read` of a PNG made a picture: the tool fence, then the `letibot-media` fence naming the item (`kind: "image"`, `mime`, `name`, `bytes`, `width`, `height`) with no byte of it inline, then the turn's reply. |
| `completion-tool-media-file.sse` | a turn that wrote a `.stl` and a `.mp4`: two media fences, each after its own call's tool fence and in call order, with `kind` `model` and `video` from the names and no `width` to claim. |
| `media-403-outside.json` | `GET /v1/sessions/{model}/media/{id}` for a file the call named OUTSIDE its workspace: `403` `outside_workspace`, and the refusal does not echo the path. |
| `media-404-no-media.json` | the same route with an id the session's rows hold no media for: `404` `no_media`. |
| `blobs-404-not-named.json` | `GET /v1/sessions/{model}/blobs/{id}` for an id no row of the session names: `404` `no_media`. |
| `blobs-403-insufficient-scope.json` | the same route with an owner token whose line is `scope=sessions:read`: `403` `insufficient_scope`. |
| `blobs-upload-201.json` | `POST /v1/sessions/{model}/blobs` with a small PNG: `201` and its id, mime, size and kind. |
| `media-413-too-large.json` | the same route for a file that grew past 64 MiB: `413` `too_large`, naming the size and the cap. |
| `model-400.json` | `POST /v1/sessions/{model}/model` with `{"llm":"nope/not-a-model","when":"now"}`: the daemon's no to the door, relayed. |
| `model-200.json` | the same route with a door the box holds a key for, on an idle session: the model moved, and `applies` is `now`. |
| `mode-200.json` | `POST /v1/sessions/{model}/mode` with `{"mode":"writes-allowed"}`: the point as the daemon's `mode` row spells it. |
| `mode-202-consent.json` | the same route with `{"mode":"allow-all"}` while a person's head is attached: nothing moved, and `pending_card` is the id the terminal was shown. |
| `visibility-200.json` | `POST /v1/sessions/{model}/visibility` with `{"visible":true}`: the page's word that a person is looking, carried to the daemon and echoed back - the word is the whole of the answer. |
| `info.json` | `GET /v1/info` with no token at all: the protocol version, the L3 floor (`oldest_client`), this build, this box, the seven fences at the version each is written at, the 39 route NAMES (never paths), and `scopes_supported: []` because no scope is enforced yet (`docs/protocol/versioning.md` PROPOSED 1 and 5). |
| `well-known-protected-resource.json` | `GET /.well-known/oauth-protected-resource` (RFC 9728) with no token: this resource, the issuer its tokens come from (the box itself), `bearer_methods_supported: ["header"]`, and `scopes_supported: []`. No `scope` appears in the `401` challenge for the same reason. |
| `well-known-authorization-server.json` | `GET /.well-known/oauth-authorization-server` (RFC 8414) with no token: the issuer and the two REQUIRED lists, both EMPTY - this box serves no `/authorize`, no `/token`, no `/device_authorization`, no `/revoke`, no `/introspection_endpoint`. Those are step 2 of `docs/protocol/auth.md`, and a document that named them would point a client at a 404. The `note` says how a token is got today. |
| `stamps-on-every-answer.txt` | five answers on one server - `200`, the `401` with no token, the `401` with a wrong one, a `404`, a `405` - each as its request line, its whole head, and its body: `X-Letibot-Protocol` and `X-Letibot-Build` on all five, `WWW-Authenticate` on the two `401`s and nowhere else, and the `401` body byte-identical to what it was before the headers existed. The streaming head is pinned by `head_api::reply::tests::the_sse_head_is_the_old_head_plus_the_stamps` instead, because a stream has no end to read to. |

## Formats

- `.sse`: the HTTP body of a streaming completion, exactly as sent (no headers): `data: {…}\n\n`
  lines, `data: [DONE]` last, plus an `event: row` line before the `data:` line of a row event.
  Keepalive comments (`: keepalive`) are dropped - they come on a timer.
- every other `.json`: line 1 is `HTTP/1.1 <status>`, then the body as sent.
- `notify-*.json`: the POST body pretty-printed. The `Authorization: Bearer <notify secret>` header
  travels with every push and is not part of the files.
- `stamps-on-every-answer.txt`: the one file here that pins HEADS. Each block is `METHOD PATH ->
  HTTP/1.1 <status>`, the head lines exactly as sent, then the body. The head is what step 1 of
  `docs/protocol/auth.md` added, so it is the one thing a body-only golden could not show.

## Placeholders

| placeholder | what the mock fills in |
|---|---|
| `chatcmpl-<id>` | the completion id |
| `<created>` | the completion's `created` second |
| `<created_ms>` | a card's `created_ms` |
| `<model>` | the model id a request was addressed by (`<name>@<box>`), and every alias |
| `<model_id>` | the session's current model id in a push |
| `<title>` | the session's display title in a push |
| `<session>` | the session id |
| `<workspace>` | a session's workspace root, and the same path in a folder list |
| `<last_activity_ms>` | a session row's last activity in milliseconds |
| `<deadline_ms>` | a value card's `deadline_ms`: when the program waiting on the value gives up |
| `<ts>` | a history item's `ts`: the transcript row's own creation time, in ms |
| `<llm>` | a session row's `llm`: its provider choice, else its model id - a session started on the box default carries that default, which differs between boxes |
| `<build>` | `X-Letibot-Build` and `/v1/info`'s `build`: `v<version>+<commit>` (`+unknown` with no commit), which is not the same in two builds of the same version |
| `<addr>` | the `host:port` a discovery document was served from: a test binds port 0, and the absolute URLs in the metadata and in the `401` challenge carry it |
| `q-<req_id>`, `adj-<req_id>`, `relay-ask:<req_id>`, `seat-ask:<req_id>`, `secret-<req_id>`, `<req_id>` | a card's id: a question's number is a sequence over the whole daemon, a relay's hash is its ask's, a value ask's number is per session; a bare `<req_id>` is a mode confirmation's, which is the asking head and that head's request - both one connection's counting |
| `<turn_id>` | the turn an interrupt stopped, or a steer's fence names: the daemon's id for it |
| `<turn_id>` | the turn an interrupt stopped: the daemon's id for it. In a history item it is the transcript row that opened the turn (`<session>#t0#<seq>`): any string stable per turn replays it |
| `<since_ms>` | how long a `letibot-notice` has been standing, in the fence and in a `status` body - a timer, never the same twice |
| `<queue_id>` | a queued prompt's row id `h<head>-<n>`: the head's counter over this session's prompts, in the list, in `withdrawn`, and in the take-back's refusal sentence |
| `<ts>` | a queue row's `ts` (the millisecond it joined the queue), a room message's (when its line was said), or a child transcript row's (its wall clock, as the daemon wrote it) |
| `<started_ms>` | a child row's `started_ms`: when that subagent was spawned. In a `letibot-tool` fence, when the call started |
| `<duration_ms>` | a `letibot-tool` fence's `duration_ms`: how long the call ran |
| `m-<media_id>` | a media item's id: the hash of the session, the call and the slot, so another session holds another one and the mock must build it, not replay it |

## Regenerate

```sh
UPDATE_FIXTURES=1 cargo test -p letibot-bridge --test head_api
```

Then read `git diff crates/bridge/tests/fixtures/head_api` and teach the mock the diff.
