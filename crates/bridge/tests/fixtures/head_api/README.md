# head-api goldens - the contract LibreChat's staging mock replays

These files are what `letibot-mcp head-api` really answered in `crates/bridge/tests/head_api.rs`
(R693), with the volatile parts replaced by placeholders. The LibreChat staging mock replays them
verbatim, and a change here is a change to teach there: the test that writes a file fails on the
next byte that differs.

Rules the set pins:

- Every card says whose it is: `"owner": "session"` for one this session raised, `"owner": "board"`
  with `seat` (the asking seat's printed handle `name@box`, as the room's `who` draws it), `seat_id`
  (the raw seat id its board is keyed by) and `board_row` (its row's title) for a board question
  relayed onto the session (`relay-ask:`, `seat-ask:`).
- Only an own card is written into a completion's text, as one `letibot-card` fence that ends the
  stream there. A board question raised mid-turn never enters the text: the stream carries on.
- `GET /v1/cards` lists both kinds. `POST /v1/cards/answer` answers both, by the card's `req_id`.
- The notify push carries both, the card and its resolution, with the same `owner`/`seat`/
  `seat_id`.
- A chat message answers nothing.
- `GET /v1/sessions`, `/v1/hosts` and `/v1/folders` are owner-only: a valid non-owner token is
  `403` `{"error":{"code":"not_owner",...}}`. A session the daemon does not hold is `stopped`
  and `live: false`; rows are newest activity first.

## Files

| file | produced by |
|---|---|
| `completion-own-question.sse` | `POST /v1/chat/completions` (stream): the session raises its own question mid-turn. The card - fence, then the markdown fallback - is ONE content delta; then `finish_reason: "stop"`, `[DONE]`. Nothing after the card. |
| `completion-board-seat-ask.sse` | the same, with a board `seat-ask:` question raised onto the session mid-turn: no card in the text, the stream carries on to the turn's reply. |
| `cards-list.json` | `GET /v1/cards` with one board question, one own permission and one own question open: all three, oldest first. |
| `cards-answer-400-out-of-range.json` | `POST /v1/cards/answer` with `choice: 9` on a two-choice question: the card stays open. |
| `cards-answer-200.json` | the right choice on an own question: the turn carries on. |
| `cards-answer-409-stale.json` | the same card answered again. |
| `cards-answer-board-200.json` | the right choice on a board question: the answer lands on the asking seat's row. |
| `notify-card.json` | the POST body to `/api/letibot/notify` when an own card is raised with no completion attached. |
| `notify-board-card.json` | the same for a board question relayed onto the session. |
| `notify-resolved.json` | the POST body when an own card is answered at a terminal head. |
| `sessions-list.json` | `GET /v1/sessions` for an owner with one live session and one stored session the daemon does not hold. |
| `hosts.json` | `GET /v1/hosts` for an owner: `local` then every `hosts.toml` name. |
| `folders.json` | `GET /v1/folders` for an owner: distinct workspace roots, newest first, at most 20. |
| `sessions-403-not-owner.json` | `GET /v1/sessions` with a valid token not marked `owner`. |

## Formats

- `.sse`: the HTTP body of a streaming completion, exactly as sent (no headers): `data: {…}\n\n`
  lines, `data: [DONE]` last. Keepalive comments (`: keepalive`) are dropped - they come on a timer.
- every other `.json`: line 1 is `HTTP/1.1 <status>`, then the body as sent.
- `notify-*.json`: the POST body pretty-printed. The `Authorization: Bearer <notify secret>` header
  travels with every push and is not part of the files.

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
| `q-<req_id>`, `adj-<req_id>`, `relay-ask:<req_id>`, `seat-ask:<req_id>` | a card's id: a question's number is a sequence over the whole daemon, a relay's hash is its ask's |

## Regenerate

```sh
UPDATE_FIXTURES=1 cargo test -p letibot-bridge --test head_api
```

Then read `git diff crates/bridge/tests/fixtures/head_api` and teach the mock the diff.
