# Conformance

The goldens in `crates/bridge/tests/fixtures/head_api/` are the contract, and this document is the
proposal that they become runnable by somebody who is not this repository: a phone app, a different
head-api, a mock of one. PROPOSED unless a line says IS.

The existing mechanism IS, and it is worth naming precisely, because the proposal is a manifest over
it, not a replacement for it.

## What exists

IS. **168 test cases with 95 `assert_golden` calls** in `crates/bridge/tests/head_api.rs`, one more call
in `crates/bridge/tests/head_api_progress.rs`, and 101 golden files. Some files are asserted from more
than one place.

Each case:

```rust
let world = World::start("own", vec![Script::Text("ok".into())]);  // a real daemon, a scripted provider
let addr = start_server(&world);                                    // head-api, in-process, loopback
let (status, body) = call(addr, "GET", "/v1/sessions", Some(TOKEN_B), None);
assert_eq!(status, 403, "{path}: {body}");
assert_golden(
    "sessions-403-not-owner.json",
    &normalise(&reply(status, &body), &volatile(&world)),
);
```

Four pieces (`crates/bridge/tests/support/golden.rs`):

| piece | what it does |
|---|---|
| `reply(status, body)` | `HTTP/1.1 <status>\n<body>\n`. This is why a JSON golden's first line is a status line and not JSON |
| `pretty(raw)` | a notify push's POST body, pretty-printed, one per `notify-*.json` |
| `normalise(text, &Volatile)` | replaces every per-run value with a placeholder, by JSON key name, and drops keepalive comments. A fence's body rides a completion as an escaped string, so some keys are masked in both spellings. It knows nothing about fences: a new volatile key inside one is caught only because the bytes differ on the next run |
| `assert_golden(name, text)` | byte compare against `crates/bridge/tests/fixtures/head_api/<name>`; `UPDATE_FIXTURES=1` writes it instead. A miss prints both and names the second thing to do: teach the LibreChat staging mock the diff |

The `Volatile` struct has exactly three fields - the session id, the display title, the workspace
path - because those are the only three facts masked by value. Everything
else is masked by rule.

The placeholder grammar IS, and a client must read these as wildcards, not as data
(the constants of `crates/bridge/tests/support/golden.rs`):

| placeholder | is |
|---|---|
| `<session>` | the session's 19-digit id |
| `<model>` | the `name@box` a completion was addressed by, and every alias of it |
| `<model_id>`, `<llm>` | a session row's model id / its `llm` (a box default differs per box) |
| `<title>` | the display title, when the case masks it |
| `<id>`, `<created>`, `<created_ms>`, `<last_activity_ms>` | what the response keeps after `chatcmpl-`, and the three clocks |
| `<deadline_ms>` | a value card's deadline: a now plus the helper's wait |
| `<req_id>` | a request id; `q-`, `adj-`, `secret-`, `relay-ask:`, `seat-ask:` keep their **prefix** and the rest is the placeholder. A mode confirmation's id is `<head>:<request>` and both halves are one connection's own counting, so the whole id is the placeholder (`id_placeholder`) |
| `<turn_id>` | the turn an interrupt stopped, a steer joined, or a history row belongs to |
| `<queue_id>` | a queued prompt's row id, `h<head>-<n>` |
| `<media_id>` | the hex part of a media id, after its `m-` |
| `<workspace>` | the session's workspace path |
| `<ts>` | the moment a row, a room line or a queued prompt was written, and the clock half of a notice's `id` |
| `<since_ms>`, `<updated_ms>`, `<changed_ms>` | how long a notice or a phase has stood, and when a board was last written or changed |
| `<started_ms>`, `<duration_ms>` | when a child or a tool call started, and how long the call ran |
| `<name>@testbox` | the host is fixed to `testbox`, so a model id in a golden always ends `@testbox` (`HOST`) |

A few fixtures carry a placeholder their own test writes: `<addr>` and `<build>` in the discovery
answers, `<item>` in `selection-200.json`.

The two tokens the suite uses are literal constants, one with the owner marker and one without
(`TOKEN_A`, `TOKEN_B`):

```text
alice  tok-alice-not-a-real-one   2026-12-21 owner
phone  tok-phone-not-a-real-one   sessions=<session>
```

`sessions=` is on the second line in the cases that share a session with it (`start_server_shared`). A
few cases write their own token file (`start_server_tokens`): a paired label, a line with `scope=`.
Two identities cover almost every golden, and a conformance suite that wants to test
scopes needs a third row per scope set.

A `.sse` golden is the SSE body as served, `data: <compact JSON>` per event and a blank line after,
normalised; the helper parses those lines back into chunks to assert against
(`sse_chunks`, `sse_events`).

Regenerate IS, and it is one command:

```console
UPDATE_FIXTURES=1 cargo test -p letibot-bridge --test head_api
```

## PROPOSED 1. A manifest beside the goldens

The goldens say what a response looks like. They do not say, in the file, what request produced it
or under which identity - that lives in the Rust, which a non-Rust client cannot read. PROPOSED: one
`crates/bridge/tests/fixtures/head_api/manifest.jsonl`, one line per golden, generated by the test
harness and checked in, so a client can be tested against the same table. One narrower manifest IS:
`crates/wire/fixtures/corpus.json` lists every golden that carries a fence and the fences in it, and
`crates/wire/tests/corpus.rs` fails on a golden it does not list. It names no request and no
identity:

```json
{"id":"sessions-403-not-owner","golden":"sessions-403-not-owner.json",
 "method":"GET","path":"/v1/sessions","identity":"non_owner",
 "expect":{"status":403,"code":"not_owner"},"tags":["auth","sessions"],"min_head":66}
```

| field | is |
|---|---|
| `id` | a slug, the same one a client's report should name |
| `golden` | the file, relative to the fixture directory |
| `method`, `path`, `query` | the request, with `path` **unaliased**: `/v1/sessions/{id}/interrupt` with `{id}` left as the placeholder, so a client that only knows aliases can still match it |
| `body` | the request body, when there is one, already normalised |
| `identity` | `owner`, `non_owner`, `anonymous`, `operator_secret`, `notify_target`, or (with scopes) a scope set name |
| `setup` | what the world looked like: `exposed`, `mode`, `pending_card`, `media_in_store`, `room_message_count`, as named keys |
| `expect` | `status`, and `code` when the body has one, and `fences` naming the fence tags the body must contain |
| `tags` | `auth`, `sessions`, `chat`, `stream`, `cards`, `rooms`, `media`, `board`, `queue`, `verbs`, `notify`, `errors` |
| `min_head` | the oldest head protocol version this case is valid for; today that is `66` for all of them (`crates/sessionlog/src/compat.rs::OLDEST_HEAD`), and it exists so a case can be added with `min_head: 99` without breaking a client pinned to 98 |
| `proposed` | `true` for a case that describes a PROPOSED behaviour no build implements yet, so a runner reports it as `SKIP`, never `FAIL` |

The manifest is **generated, never hand-written**: a case that asserts a golden emits its own line. A
hand-written manifest drifts from the goldens on the first `UPDATE_FIXTURES=1` run, and then the
suite tests nothing.

## PROPOSED 2. Three runners over one manifest

**Server runner (Rust, exists today).** `UPDATE_FIXTURES=1` off, this is the server's conformance
gate: the real head-api answers, and the golden is the expected answer. Extend it to read the
manifest, so a case whose golden exists but whose manifest line does not is a failure - that is how
the manifest stays honest.

**Client runner.** A black-box replay: for each manifest line, send the request against a live
head-api (or a mock of one) and assert the parse. It asserts three things, in this order, because a
client that fails the first cannot be trusted on the third:

1. **Transport**: the status, and for a `.sse` case that the stream is `text/event-stream` with
   `data:` lines and blank separators, and that a normalised event stream matches the golden's lines.
2. **Shape**: every key the golden has is present with the same JSON type, and no key the golden
   lacks is required. Extra keys the client does not know are **not** a failure - this is the rule
   that lets a 98 client pass against a 99 server.
3. **Values**: the placeholders match (`<session>` matches `\d{19}`; `<media_id>` matches
   `[0-9a-f]{24}`; `<req_id>` matches the prefix plus anything), and every literal value in the
   golden matches exactly.

A runner is allowed to fail at level 1 and stop: a level-3 mismatch reported on top of a broken
stream is noise.

**Mock runner.** The LibreChat staging mock (`e2e/staging/mock/fixtures/head_api/*.json` in the fork)
serves these goldens. The fork's captures are raw HTTP, first line `HTTP/1.1 <status>`, second line
the body - the same shape `reply()` writes, which is why the goldens drop straight in. PROPOSED: one
command that copies the goldens into the mock's fixture directory and fails if a golden has no mock
case, because today the pairing is manual and the `assert_golden` failure message is the only thing
reminding anyone (`crates/bridge/tests/support/golden.rs::assert_golden`).

## PROPOSED 3. Coverage rules

The suite is thin in three places. PROPOSED rules so it cannot get thinner:

1. **Every documented route has at least one golden per refusal it can produce.** A scan of the
   `api_error(…)` and `openai_error_code(…)` call sites against the golden files finds these codes
   named in none:

   | status | codes no golden names | |---|---| | 400 | `bad_emoji`, `bad_request`, `bad_status`,
   `bad_when`, `delivery_needs_prompt`, `dm_needs_to`, `empty_body`, `follow_needs_stream`,
   `invalid_kind`, `invalid_model`, `invalid_project`, `invalid_query`, `invalid_request`,
   `no_content`, `no_line`, `no_title`, `no_visible`, `unknown_delivery`, `unknown_mode`,
   `unknown_verb` | | 404 | `no_board`, `no_message`, `no_project`, `no_route`, `no_seat`,
   `no_session`, `term_off` | | 405, 413, 415 | `wrong_method`, `blob_too_large`, `bad_mime` | | 409
   | `already_there`, `project_exists`, `refused` (`mode-202-consent.json` pins the *ask*, not the
   refusal) | | 500 | `marks_unwritable`, `no_store`, `projects_unreadable`, `registry_unreadable`,
   `registry_unwritable`, `store_unreadable`, `term_unavailable`, `transcript_unreadable` | | 502 |
   `chat_head_unsupported`, `daemon_too_old`, `host_unreachable`, `no_daemon`, `wake_failed` | | 503
   | `box_unlinked`, `box_unreachable`, `session_waking`, `term_unavailable` |

   Some of these are asserted by a test on the code alone (`dm_needs_to`, `unknown_delivery`,
   `no_daemon` and others), which pins the word and not the body.

   The other refusal families **are** covered, and it is worth naming them so the gap is not
   overstated: media has `media-403-outside.json`, `media-404-no-media.json`,
   `media-413-too-large.json`; the rooms have `rooms-read-404.json` (`unknown_chat_room`) and
   `rooms-post-400-too-long.json`; the session routes have `sessions-403-not-owner.json`,
   `sessions-start-400-host.json`, `sessions-start-400-folder.json`, `sessions-wake-404.json`,
   `interrupt-404.json`, `queue-withdraw-404.json`, `child-transcript-404.json`,
   `tool-404-no-call.json`, `model-400.json`, `verb-400-not-allowed.json`,
   `todos-patch-403-not-yours.json`, `cards-answer-409-stale.json`. The 5xx codes are mostly the
   ones a test has to arrange a broken world for, which is why they are thin. Separately: **the five
   `/v1/operator/*` routes and the whole pairing flow have no goldens at all**. A route with no
   golden for a code has no contract for it, and `errors.md` is then describing the code from the
   source alone.
2. **Every fence tag has a golden.** IS: every golden with a fence is in the corpus manifest, and
   each fence in it is checked against the contract's keys (`crates/wire/src/corpus.rs::check_found`).
   PROPOSED the same rule in reverse for the client runner: a fence tag in a
   response that no golden of that route contains is reported as `UNKNOWN_FENCE`, which is how a
   client learns a new fence exists without a spec change.
3. **Every error code in `errors.md` appears in at least one golden.** A generated check: walk the
   `api_error` / `openai_error` / `PairError` / `RoomError` call sites for their code strings, and
   fail on a code with no golden naming it. Today that list is not empty, and it is exactly the list
   in rule 1.

## PROPOSED 4. The identity matrix

Today's matrix is two tokens. PROPOSED a named identity per row, so a scope grant is testable:

| identity | is | today |
|---|---|---|
| `owner` | a token file line with `owner` | `TOKEN_A` |
| `non_owner` | a line without it | `TOKEN_B` |
| `anonymous` | no `Authorization` header | exercised (401s) but not asserted as goldens |
| `operator_secret` | the `head-api.json` secret on `/v1/operator/*` | exercised, no goldens |
| `notify_target` | the mock's side of the push | 4 goldens (`notify-*.json`) |
| `scope:<set>` | PROPOSED: one identity per scope set from `auth.md` | does not exist |

PROPOSED: the pairing flow gets goldens too. It has none today - `POST /v1/pair/start`, `/poll`,
`/cancel`, `/operator/pair/lookup`, `/approve`, `/deny`, `/links`, `/revoke` have no fixtures at all,
and pairing is the one flow where a wire-format mistake bricks a client's first contact. The codes
are random, so the golden must mask `device_secret` (32 bytes hex), `code` (`XXX-XXX`) and the
minted token; PROPOSED the placeholders `<device_code>`, `<user_code>` and `<access_token>`, and the
rule that a masked field must be asserted for **shape** (`[A-Z2-9]{6}`, `[0-9a-f]{64}`) so masking
does not mean not-testing.

## PROPOSED 5. What a conformance report says

A client or server that runs this suite publishes:

```text
letibot-protocol: 98            # PROTOCOL_VERSION it speaks
letibot-build: 0.9.4-g1a2b3c    # a build string
oldest_head: 66
cases: 101  pass: 98  fail: 1  skip: 2
  FAIL rooms-read-404.json      # level 2: body is flat {"error":…}, expected {"error":{"code":…}}
  SKIP auth-introspect.json     # proposed
  SKIP rooms-roster.json        # proposed
```

Three rules about the report:

* a **`proposed: true` case never fails a build**. It is reported `SKIP` on a build that does not
  implement it. Otherwise the suite would be red by construction, and a red suite is ignored.
* a **level-2 (shape) failure is a protocol break**, not a test failure. It is what the `403` shape
  divergence in `errors.md` would have been caught by, and it is the only class of failure that
  should block a landing.
* a **level-3 (value) failure on a literal** means the server changed an answer a client depends on.
  That is the golden's whole purpose, and the existing failure message already points at the second
  half of the job: teach the LibreChat staging mock the diff.

## PROPOSED 6. L1 has a corpus for itself, and none for a third party

The goldens above cover L3 only. The NDJSON frame protocol (L1) has unit tests per frame in
`crates/sessionlog/src/protocol.rs` and a compatibility floor test for each version
(`crates/sessionlog/src/compat.rs`). IS: `crates/sessionlog/tests/wire_golden/v<N>/` keeps one fixed
exchange per protocol version since 78, as that build's daemon and head wrote it, and
`crates/sessionlog/tests/wire_skew.rs` decodes it with today's build. It holds the frames of one
exchange, not every variant. PROPOSED, for whoever writes a non-Rust head:
`crates/sessionlog/tests/fixtures/frames/` with one file per `ClientFrame`/`ServerFrame` variant -
the JSON as on the wire, plus the version it appeared in from the `*_SINCE` constants
(`crates/sessionlog/src/protocol.rs`) - and the same `assert_golden` mechanism over them. Without
it, a third-party head has to read Rust enums to build one.

## How to run what exists today

```console
cargo test -p letibot-bridge --test head_api           # the cases, goldens pinned
UPDATE_FIXTURES=1 cargo test -p letibot-bridge --test head_api   # rewrite the goldens
```

IS, and it is the reason the goldens can be trusted: each case starts a **real** daemon on a loopback
socket with a scripted provider, opens the session through the store and sets `remote_control`
(`expose`), and drives head-api as a client over TCP
(`request`, `call`). Nothing is stubbed between the two halves, so a golden
mismatch means head-api really answers differently now.
