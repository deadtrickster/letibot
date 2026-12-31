# Versioning

Four independent version axes. A change to one does not move another, and a client that assumes they
travel together will misread a box that was upgraded on one side only.

## The numbers

IS.

| axis | now | floor | where |
|---|---|---|---|
| head protocol (L1) | 93 | `OLDEST_HEAD` = 66 | `crates/sessionlog/src/protocol.rs:15`; floor computed at `crates/sessionlog/src/compat.rs:176`, asserted 66 at `compat.rs:443` |
| room coordinator (L2) | 20 | `OLDEST_CLIENT` = 11 | `crates/room/src/wire.rs:31` and `:35`; the series is in `docs/room.md`, **Versions** |
| head-api (L3) | 1 (`X-Letibot-Protocol`) | `HEAD_API_OLDEST_CLIENT` = 1 | `head_api.rs:254-255`, answered by `GET /v1/info` |
| fences (inside L3) | `letibot-tool`, `letibot-card`, `letibot-files`, `letibot-notice`, `letibot-media`, `letibot-delivery` all 1 | - | `head_api.rs:1781-1785`, `:7964`; `head_api/notices.rs:18`; `head_api/media.rs:211` |
| token file grammar | `<label> <token> [YYYY-MM-DD] [owner]` | the two-word form | `crates/bridge/src/head_api.rs:626-653` |

## L1: how the head protocol moves

IS. The bump rule, from the source (`protocol.rs:12-14`):

> Bumped when a frame's meaning changes in a way the other side cannot parse: a new variant is a
> deserialisation fault in the middle of a turn. The daemon accepts a differing head and says so,
> translates for an older one (`compat::SINCE`), and refuses by name only below `OLDEST_HEAD`.

Three mechanisms carry a change, and they are chosen by what breaks:

1. **An additive field with `#[serde(default)]`.** No bump is strictly needed to keep the peer
   parsing, but a `*_SINCE` constant is still written and a `SINCE` row still added, because a head
   that wants to *read* the field needs to know whether it can. The comments say so in so many words:
   "there is nothing to translate, and the row is here because a bump is never free"
   (`protocol.rs:84-88`, `SUMMARY_TAIL_SINCE`).
2. **A whole new variant.** That is a parse fault for the older half, so it gets a bump and a rule
   about who may send it. A daemon-to-head variant is *not sent* to an older head
   (`FIRST_BYTE_SINCE` `protocol.rs:34-39`, `DOOR_QUEUE_SINCE` `:28-32`). A head-to-daemon variant is
   sent **only** to a daemon at or past the number, because an older daemon fails the frame and
   answers `Bye`, which ends the connection the asker was holding
   (`MODE_WITHDRAW_SINCE` `protocol.rs:52-56`, `OPERATOR_SHELL_INTERRUPT_SINCE` `:108-113`,
   `QUEUE_READ_SINCE` `:41-44`, `DRIVER_TODOS_SINCE` `:66-68`).
3. **A named feature, negotiated per attach.** When a change arrived under a number without a bump,
   the head asks by name instead: `Caps.features` in, `ServerFrame::Features {accepted}` back, once
   per attach after `Hello`, and "a head must not use a feature missing here"
   (`protocol.rs:1524-1527`). The names today are `queue_prompt_v1` and `usage_poll_v1`
   (`FEATURE_QUEUE_PROMPT` `:482`, `FEATURE_USAGE_POLL` `:486`, `DAEMON_FEATURES` `:490`), and the
   reason is documented: `Prompt.delivery` "arrived under 76 without a bump, so a head asks for
   `FEATURE_QUEUE_PROMPT` and queues only when the daemon echoed it" (`protocol.rs:70-73`).

### The compat table

IS. `compat::SINCE` is a list of `Since {version, what, translated}`
(`compat.rs:18-24`, table at `:32`). Every frame the daemon sends unasked goes through this module:
the `Hello` and `Resync` snapshots, and each event (`compat.rs:1-2`).

* `OLDEST_HEAD = newest(SINCE, false)`: the newest change the module does **not** translate. Below it
  the `Hello` itself would fail the head's decoder, so the attach is refused by name instead
  (`compat.rs:174-176`, refusal at `crates/sessionlog/src/server.rs:1076-1091`).
* `floor_change()` names the change that sets the floor, and the refusal quotes it
  (`compat.rs:178-184`, `server.rs:1086-1087`).
* `CURRENT_FROM = newest(SINCE, true)`: heads at or past it need nothing from here (`compat.rs:186`).
* `snapshot_for(head, s)` rewrites a snapshot into what that head can decode (`compat.rs:201-222`);
  below `PARKED_SINCE` a `TurnState::Parked` becomes `Interrupted {partial_kept: true}`, because the
  park is terminal for the turn, which is what an interrupt that kept its text says
  (`compat.rs:211-220`). `todos_for` does the same for todo authorship (`compat.rs:224-227`).

### The skew rules, as a client sees them

IS (`server.rs:1076-1109`):

| head says | daemon at 93 does |
|---|---|
| `< 66` | `Bye`, naming both versions, naming `OLDEST_HEAD` and the change that set it, and telling the operator to restart the head from the daemon's build |
| `66..92` | served, translated by `compat` where the table says `translated: true`, and a skew line is written into the conversation once per head |
| `93` | served, nothing translated |
| `> 93` | served: "a newer head judges the skew itself" (`server.rs:1093-1095`), and the skew line says the two builds are not the same install and that frames the other half cannot read are reported as they arrive and skipped |

The skew is **said in the conversation, once per head, because a log line is not a place an operator
looks** (`server.rs:1093-1095`). The test that keeps this honest is
`crates/sessionlog/tests/protocol_skew_warns.rs`, and the one that keeps `Features` always answered
is `crates/sessionlog/tests/features_always_answered.rs`.

A head reading a daemon older than itself shows the unit it means: a newer head reading an older
daemon's `CompactionProgress` shows the ledger's count with **its** unit named, "because a bare `tok`
on that figure is the other unit's name and 3x the size on a door with another tokenizer"
(`protocol.rs:100-106`). That is the standard the skew rule is aiming at: an older frame is read
correctly or not at all, never plausibly.

## L2: the room coordinator

IS. `ROOM_PROTOCOL_VERSION` is 20 and the coordinator serves clients from `OLDEST_CLIENT` (11) up;
anything else gets `Bye` with `protocol_refusal`'s sentence (`crates/room/src/wire.rs:31`, `:35`).
20 is the fleet room, and it moved the number for fields rather than a frame: `fleet_id` and
`thread_fleet` on a line, and the `note` a `who` answers. A reader at 19 names none of them, so it
decodes the line and drops them; a coordinator at 19 answers `unknown room` to a frame that names
`fleet`, which is a refusal and not a lost socket. `crates/room/tests/fleet_wire.rs` holds the bytes
a line crosses a link as, and decodes them at 19.

The room's rule about mid-series frames is the one a client must respect: "the number moves at
release points: a frame added mid-series rides the current number, so an older coordinator of the
same number does not know it. `MayPrompt` and Hello's `share` and `family` arrived that way under 12:
a client asks `wire::frame_refusal` before it sends one, and a coordinator that cannot read a line
answers `Bye` naming it (`unreadable_sentence`) instead of closing the socket in silence"
(`docs/room.md:983-990`).

Neither number moved for a `serde(default)` addition whose meaning an old reader keeps: `evidence` on
a say is a `refs` entry of a new kind, and the `note` a `said` carries is defaulted and empty for
every post the room has nothing to add to (`docs/room.md:992-995`). 20 is the exception, and what
makes it one is the room rather than the field: a box at 19 has no `fleet` to file a line in, so a
line that crosses the link would be refused there, and the bump is what says so out loud.

## L3: head-api has a version

IS. Since step 1 of `auth.md`'s migration (issue #6750) the HTTP surface carries its own number. What a
client has:

* **Two headers on every response.** `X-Letibot-Protocol: 1` and `X-Letibot-Build: v0.7.2+<sha>`,
  written by the head-api writer (`head_api/reply.rs:19-24`) so they are on a `401` and a `404` as
  much as on a `200`. The build is `exe_stamp::mine()` (`exe_stamp.rs:29`) - the same string
  `exe_stamp` compares - and not a bare sha, so a bug report names a build a person can find. The
  shared `browser::http` writer is untouched: the browser, the guide and the docs server speak no
  protocol and say nothing about one.
* **A discovery route.** `GET /v1/info`, unauthenticated because it names no session
  (`head_api.rs:2994-3003`), answering:

  ```json
  {"protocol":"1","oldest_client":"1","build":"v0.7.2+e5847bfda…","box":"lab1x2",
   "fences":{"letibot-tool":1,"letibot-card":1,"letibot-files":1,"letibot-notice":1,
             "letibot-media":1,"letibot-delivery":1},
   "routes":["info","chat.completions","models.list","cards.list","cards.answer","cards.secret",
             "sessions.list","…","operator.links","operator.revoke"],
   "scopes_supported":[],
   "auth":{"bearer":"opaque","authorization_servers":["http://lab1x2:3080"]}}
  ```

  `oldest_client` is a field of its own (the floor below), the `letibot-tool` fence is **1**, and
  `scopes_supported` is empty because no scope is enforced yet - step 2 writes them.
  `routes` is a set of stable names, not paths, so a path can move under a client that knows the
  name (`head_api.rs:3219-3224`). This is the L3 equivalent of `ServerFrame::Features`
  (`protocol.rs:1524-1527`) and of the room's `rooms` frame. Q15.
* **The floor, named.** `HEAD_API_PROTOCOL` and `HEAD_API_OLDEST_CLIENT` sit next to the routes
  (`head_api.rs:254-255`); `/v1/info` answers the floor and the startup line prints both
  (`head_api.rs:8495-8499`). L3 has never moved, so both are 1: nothing that speaks 1 is refused for
  speaking 1. Q16.
* **The `401` names the metadata.** `WWW-Authenticate: Bearer resource_metadata="<base>/.well-known/
  oauth-protected-resource"` on every `401` (`head_api/reply.rs:99`), with no `scope` parameter
  because there is no scope to name yet. The body is the one this server always answered with.
* **Fence versions.** Every structured block carries `version`, and every key of a fence's current
  version keeps its meaning; `version` says which shape a client is reading
  (`docs/remote-control.md:459-461`). The six are answered from the constants the writers emit
  (`head_api.rs:3208-3217`, `:1781-1785`, `:7964`), so `/v1/info` cannot claim a version the wire
  does not carry.
* **A 404 for an unknown route**: `{"error":{"message":"no route /x","type":…}}`
  (`head_api.rs:3168`). A client learns a route is missing by asking for it.
* **The goldens** (`crates/bridge/tests/fixtures/head_api/`, README there): the byte-level contract,
  regenerated only by `UPDATE_FIXTURES=1` and reviewed as a diff.
* **A daemon-version door on two routes**: the queue read and take-back answer `502 daemon_too_old`
  when the daemon holding the session speaks below 93 (`head_api.rs:4098-4107`, `:4173-4182`). That
  is L1's number leaking into L3 because the bridge cannot ask a daemon a frame it cannot parse.

What is still missing is a `Sunset` on a route being retired and a rule for a fence version that
cannot keep every key: both below.

## PROPOSED: versioning head-api

1. **A discovery route.** Shipped: see L3 above, with the three places the answer differs from the
   JSON proposed here. Q15.
2. **Two response headers on every response.** Shipped: see L3 above. Headers, not a body field,
   because they are on the 401 too.
3. **The `Sunset` header on a route being retired.** RFC 8594 defines exactly this case: a resource
   with a limited lifetime known in advance, decommissioning rather than a replacement offered at the
   same URI. A `Sunset: <HTTP-date>` plus `Link: <…/docs/protocol/…>; rel="sunset"` is the standard
   signal, and `draft-dalal-deprecation-header-03` adds `Deprecation` and a `rel="deprecation"` link
   for the earlier "still works, stop using it" stage. Both are drafts-to-standard-shaped, cheap, and
   already understood by clients. PROPOSED: `Deprecation` at the announcement, `Sunset` at the
   removal date.
4. **A deprecation rule for fences.** A fence's `version` moves only when a key changes meaning.
   When a fence gains a version, the server emits **both** blocks for one release (the old one and
   the new one, adjacent, each with its own `version`). A bump that keeps every old key needs no dual
   emission. The `letibot-tool` fence is 1, which is what `/v1/info` answers.
5. **A floor, and a number to say it.** Shipped: `HEAD_API_OLDEST_CLIENT` (`head_api.rs:255`),
   answered by `GET /v1/info`, printed at startup, and asserted in a test
   (`head_api.rs:9783`). L1 and L2 both already publish a floor (`compat.rs:176`,
   `docs/room.md`); L3 publishes one too. Q16.
6. **Never reuse a version number.** L1's history shows the cost: `Prompt.delivery` arrived under 76
   without a bump and `Speaker::Peer` under 74 without one, and the consequence is written into the
   constants to this day ("a 74 daemon may still store a peer's line as the operator's",
   `protocol.rs:62-64`; "a 74 head may lack it as well", `compat.rs:27`). A mid-series frame is a
   permanent exception that every future reader has to know. The room has the same hazard and names
   it (`docs/room.md:983-990`). The rule PROPOSED here is: on L3, a change that a client must know
   about moves the number, full stop.
