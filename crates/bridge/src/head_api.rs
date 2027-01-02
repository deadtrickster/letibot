//! `letibot-mcp head-api`: an OpenAI-compatible endpoint that makes LibreChat another head of a
//! letibot session.
//!
//! ```text
//!   LibreChat ──POST /v1/chat/completions, Bearer <token>──▶ this ──unix socket──▶ the session's daemon
//! ```
//!
//! Every completion is an EPHEMERAL HEAD: it attaches over the head protocol, sends the user's
//! line as a `Prompt` frame (queued if a turn is running), renders the session's own events as
//! OpenAI SSE, sends `/stop` as an `Interrupt`, and detaches when the turn ends or the client goes
//! away - never interrupting on a disconnect: a stream LibreChat aborts is a detach and the turn
//! carries on, so its Stop button calls `POST /v1/sessions/{model}/interrupt`, the same `Interrupt`
//! by the id a chat addresses (202 `{"interrupting":true,"turn_id":…}` while a turn runs, 200
//! `{"interrupting":false}` idle, 404 unknown), open to every token that may chat. A completion
//! following the interrupted turn ends on one `_Stopped._` line. A chat message is ALWAYS a
//! prompt: this server never guesses that a message answers a card.
//!
//! Cards are answered only through the explicit card API, because LibreChat draws them in a dock
//! above the composer:
//!
//! * `GET /v1/cards?model=<model id>` lists the open cards THIS session raised itself (own
//!   permission and question cards, never board/todo operator questions and never another
//!   seat's ask), oldest first, and with them the value asks open right now. Each card is
//!   `{req_id, kind, title, body, choices: [{index, label}], free_reply, created_ms}` with 1-based
//!   choice indexes; an own permission card's `allow_always` choice also carries
//!   `kind: "allow_always"` and `rule` (its default glob), and a board card keeps
//!   `allow_always_hidden: true`. A card the gate asked an oracle about carries `advice`
//!   (`{consulted, would, by, basis, cites, unsure, latency_ms}`), in the fence too.
//! * A value ask - `sudo`'s password, an `ssh` passphrase, a key `letibot-secret` was asked for by
//!   name - is listed as a card of the same shape with `kind` `sudo` or `secret`, `masked: true`,
//!   no choices, `free_reply: false`, and `deadline_ms` (when the helper gives up) beside the
//!   usual keys. `text` - a plain value, shown unmasked - is a dock kind head-api has no ask for:
//!   every ask the daemon holds is a password or a key, so `masked` is never said to be false. A
//!   value card carries NO value: head-api holds no copy of one to write, and the answer goes on
//!   one frame to the program waiting for it.
//! * `POST /v1/cards/secret` with `{"model","req_id","value":"..."}` gives the value and
//!   `{"model","req_id","refuse":true}` refuses it, this command only: 200 `{"accepted":true}`
//!   when a helper was waiting on it, 200 `{"accepted":false}` when nothing was (its helper had
//!   given up), 404 `{"error":"stale"}` when the card is no longer open, and 400 for a body that
//!   sends both, neither, or a value over `SECRET_VALUE_MAX` bytes (`value_too_long`).
//!   `POST /v1/cards/answer` refuses a value card with 400 `use_secret_route`: an option number is
//!   not a password.
//! * `POST /v1/cards/answer` with `{"model","req_id","choice":<index>,"pattern"?: "<glob>"}` or
//!   `{"model","req_id","text":"..."}` (text only on a `free_reply` card) answers one
//!   card: 200 `{"answered":true}`, 409 `{"error":"stale","code":"card_expired"}` when the card is
//!   gone, already answered or its session is no longer exposed, 400 for an out-of-range choice, text on a permission card, `pattern` on any choice
//!   but an own `allow_always` (`pattern_not_allowed`), or the `allow_always` rung of a board
//!   card. An own `allow_always` writes the rule: `pattern` trimmed, else the choice's `rule`.
//! * Card changes still reach LibreChat through the notify push, whose payloads carry `req_id` so
//!   the client can refetch `GET /v1/cards`.
//! * Every card is this session's own (`"owner": "session"`) or a board question relayed onto it
//!   (`relay-ask:`, `seat-ask:`; `"owner": "board"` with `seat` - the asking seat's printed handle
//!   `name@box` - `seat_id`, the raw id its board is keyed by, and `board_row`). Only an
//!   own card is written into a completion's text, as one `letibot-card` fence that ends the stream
//!   there. The dock lists and answers both, the push carries both; a child's card and a peer's are
//!   the TUI's alone.
//!
//! A verb is explicit, never parsed out of a chat message: a completion's text is always a prompt,
//! so `/compact` typed into LibreChat reaches the model as words. The separate door is owner-only:
//!
//! * `GET /v1/sessions/{model}/verbs` lists the verbs a chat may run, each `{verb, args, about}`:
//!   the ones this server answers itself with the TUI's own frames (`compact`, `rename`, `archive`,
//!   `close`), then the daemon's (`tools::CHAT_VERBS`).
//! * `POST /v1/sessions/{model}/verb` with `{"line":"/effort low"}` runs one: 200
//!   `{verb, ok, text}`, `text` being the daemon's own reply and `ok` its verdict; 400
//!   `verb_not_allowed` for a verb the daemon knows and a chat may not run (`/login`, `/gate`), and
//!   for `/restart`, which needs the launcher; 400 `unknown_verb` for a word nobody knows.
//!
//! A session's model and mode move from the chat too, under `/v1/sessions/{model}/…`, owner-only
//! like the verb routes:
//!
//! * `GET /v1/sessions/{model}/models` is the TUI's model picker, read over the daemon's own
//!   `Settings` rows: `{current, models: [{id, label, window, hosting, current}]}`. `hosting` is
//!   `self` for a door that needs no credential and `cloud` for one a key is held for; `window` is
//!   the count its facts line spells, or `null` for one nobody named.
//! * `POST /v1/sessions/{model}/model` with `{"llm":"provider/model","when":"now|turn_end|on_compaction"}`
//!   sends the daemon's `/models` line: 200 `{current, applies}`, where `applies`
//!   is the moment the switch took. A door this box cannot take is 400 `unknown_model`, a word that
//!   names no moment 400 `bad_when`, and the refusal of a door whose window cannot hold the
//!   conversation is 409 `window_too_small` carrying both counts.
//! * `POST /v1/sessions/{model}/mode` with `{"mode":"default|writes-allowed|allow-all"}` - the
//!   daemon's parser's words - moves a point: 200 `{mode}`, spelled as the daemon's row spells it.
//!   `allow-all` is a person's answer, so it is ASKED: 202 `{pending_card}`, and the daemon puts that
//!   card in front of a terminal's head only. The dock lists it from this server's own record until
//!   a person answers, and an answer sent from the dock is the daemon's refusal (409).
//!
//! `POST /v1/sessions/<id>/wake {"model"?: "<name>"}` is owner-only: it brings a stored session
//! back into its folder's daemon (started on the id when down, resumed when the daemon holds none
//! of it) and turns `/remote-control on`, so the session answers `/v1/models` and a completion.
//!
//! The two status routes are owner-only too, and both answer for the model id a chat addresses:
//!
//! * `GET /v1/sessions/{model}/status` answers `{state, llm, mode, ctx, turn_id, notice,
//!   progress}`: what a chip bar and a chat's wait line draw. `state` is `running`, `asking`, `idle`
//!   or `stopped` (a session the store holds and no daemon answers for), `ctx` is `{resident,
//!   window, cached_pct}` from the row's own last measurement, `notice` is the latest provider
//!   trouble still unresolved - the same object the stream carries, or `null` - and `progress` is
//!   what the running turn is doing, in one of six phases, or `null` while no turn runs ([`progress`]).
//! * `GET /v1/sessions/{model}/modes` answers `{modes: [{mode, about}], current}`: the three
//!   points a chat has words for, and where this session stands among them.
//!
//! A chat may also look sideways at what the session is running and at what its person is tracking,
//! both owner-only and both read from the daemon's own answers rather than a second source:
//!
//! * `GET /v1/sessions/{model}/children` answers `{children: [{id, title, state, model,
//!   started_ms, last_message_preview, context_tokens?}]}`: the subagents this session spawned, by the subagent
//!   pane's own rule for who is whose child. `state` is `running`, `done`, `stopped mid-turn`,
//!   `idle` or `stopped`.
//! * `GET /v1/sessions/{model}/children/{child}/transcript?limit=&before=&reasoning=1` answers
//!   `{child, rows, total, dropped, next_before, open_cards?}`: a read-only page of that child's
//!   rows, newest `limit` below `before`, each row `{i, ts, kind, text|block|calls}`. `next_before`
//!   is the cursor for the page one row older, `null` at the top. 404 `no_child` for a session that
//!   is not this one's to read.
//! * `GET /v1/sessions/{model}/todos` answers `{todos: [{content, status, by, needs}]}`, and
//!   `POST` / `PATCH` it with `{"content","status"}` adds or moves the person's OWN row. Both
//!   writes answer 202 `{"accepted":true,…}` because the frame is queued and `GET` is where it is
//!   read back; a row another author wrote is 403 `not_yours`, one the board does not hold is 404
//!   `no_row`, and a row said twice is 409 `already_there`.
//!
//! `GET`/`PUT`/`DELETE /v1/sessions/{model}/selection` is the selection the session's heads share,
//! kept by the daemon with an optimistic `rev` (409 `stale_rev`); [`selection`] has the shapes.
//!
//! `POST /v1/sessions {"folder","host","model"?,"mode"?,"prompt"?}` is owner-only too: it opens a
//! NEW session for the chat through the chain `leticode_start` runs, in a folder `GET /v1/folders`
//! lists and on a host `GET /v1/hosts` lists, turns `/remote-control on`, and answers `201` with
//! the row `GET /v1/sessions` spells for it. A start the chain refuses is `502 start_failed`.
//!
//! The box's ROOMS are owner-only too, and they answer for the box rather than for one session:
//! `GET /v1/rooms` lists them, `GET`/`POST /v1/rooms/{room}/messages` reads one and says a line in
//! one, and `GET /v1/rooms/events` streams them live, each row naming its `room`.
//! `GET /v1/rooms/announcements` lists every pinned `announce`, the banners a chat keeps up until
//! the line is unpinned. head-api opens the coordinator's operator seat itself - the same one the
//! TUI's room pane speaks through - so a posted line is authored `operator`, the room's own
//! refusals come back as the room's own code and sentence, and reading moves no cursor. A line in
//! `dm` names its other party in `to`, or names a dm thread's root in `thread` and the room reads
//! the party off it. [`rooms`] has the shapes. `POST /v1/rooms/blobs` puts one picture or text
//! file in the coordinator's blob store, a line names its id in `attachments`, and
//! `GET /v1/rooms/blobs/{id}` reads the bytes back.
//!
//! What a call made that is not text reaches the chat as a PAIR of fences and one route. After the
//! `letibot-tool` fence of the call that made it comes one `letibot-media` fence -
//! `{version, call_id, items:[{id, kind, mime, name, bytes, width?, height?}]}`, `kind` one of
//! `image`, `model`, `video`, `file`, and never a byte of the media itself - and `GET
//! /v1/sessions/{model}/media/{id}`, owner-only like every route under `/v1/sessions/`, answers
//! those bytes with the item's own `Content-Type`. The id is `m-` and a hash of the session, the
//! call and the slot, so it is not a path and another session's id is no route here. A file is
//! answered from inside the session's workspace only (`403 outside_workspace` for one outside it,
//! `404 no_media` for one gone) and up to 64 MiB (`413 too_large`). The contract is `mod media`;
//! `docs/remote-control.md` has the section. Bytes in the blob store are `…/blobs/{id}` by content
//! id, with Range and an immutable cache, behind `media:read` (`mod blobs`).
//!
//! Auth is a bearer token file (0600) with one `<label> <token>` per line. The label is the
//! source recorded on the head this request attaches as (`librechat:<label>`), and the words stay
//! the operator's (`Voice::Operator`) - a LibreChat account is an operator's own head, not an
//! agent. A line may also carry its `YYYY-MM-DD` date and the `owner` marker, in that order:
//! `<label> <token> [YYYY-MM-DD] [owner]`. Only an `owner` line may list, start or wake sessions.
//!
//! Claude Code conversations on this box are a read-only session kind of their own,
//! `/v1/claude-code/sessions[/{id}/history|/events]`, owner-only (`claude_code`).
//!
//! `GET /v1/term` (off unless `--term`, owner only) is a websocket terminal on the box: byobu or
//! the TUI on one session (`term`, `docs/protocol/terminal.md`). A coded error gains
//! `error.known_issue` when the operator's `known-issues.toml` names its code (`known_issues`).

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::head::SlashSaid;
use crate::tools::{CHAT_HEAD_VERBS, CHAT_VERBS};
use letibot_sessionlog::activity::Activity;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::{
    Decider, DecisionOption, Envelope, ModelAdvice, OptionKind, SessionEvent, SubagentAsk, TodoBy,
    TodoEntry, TodoStatus, display_target,
};
use letibot_sessionlog::protocol::{
    Ack, Caps, FEATURE_QUEUE_PROMPT, HEAD_VISIBILITY_SINCE, MODEL_DOWN_KEY, MODEL_FACTS_KEY,
    MODEL_KEY, MODEL_KEYLESS_KEY, MODEL_KEYS_KEY, MODEL_LABELS_KEY, MODEL_SELF_KEY,
    MODELS_PENDING_KEY, PeekShape, PromptDelivery, QUEUE_READ_SINCE, REJECT_HELD_ELSEWHERE,
    REJECT_NOT_IN_STORE, ServerFrame, SettingRow,
};
use letibot_sessionlog::question::QuestionAnswer;
use letibot_sessionlog::registry::{SessionBrief, StoredEnd};
use letibot_sessionlog::view::{
    CallState, OpenDecision, OpenSecretAsk, Snapshot, SnapshotItem, TurnState,
};
use letibot_tokencore::store::{RowJson, StoreError, StoredSession};
use letibot_transcript::{
    Speaker, ToolCall, ToolEditExcerpt, ToolOutcome, TranscriptItem, UserPart,
};
use notices::{
    Notice, no_reply_notice, notice_block, notice_id, notice_of, turn_continues_notice,
    woken_notice,
};
use serde_json::{Value, json};

/// The most bytes one completion body may be. LibreChat resends the whole history on every
/// message and this server ignores all of it but the last user line; the bound is memory, not
/// meaning.
pub const MAX_BODY: usize = 16 * 1024 * 1024;

pub const PATH_MODELS: &str = "/v1/models";
pub const PATH_CHAT: &str = "/v1/chat/completions";
pub const PATH_CARDS: &str = "/v1/cards";
pub const PATH_CARDS_ANSWER: &str = "/v1/cards/answer";
/// The only door a value card is answered at - a choice is not a password.
pub const PATH_CARDS_SECRET: &str = "/v1/cards/secret";
pub const PATH_SESSIONS: &str = "/v1/sessions";
pub const PATH_HOSTS: &str = "/v1/hosts";
pub const PATH_FOLDERS: &str = "/v1/folders";
/// The two verb routes, each `PATH_SESSIONS/<model id>/` + this tail.
pub const SESSION_VERBS_TAIL: &str = "verbs";
pub const SESSION_VERB_TAIL: &str = "verb";
/// The three read-only session routes, each `PATH_SESSIONS/<model id>/` + this tail. `history` is
/// the conversation as the store holds it, for a chat that opens a session it did not start:
/// owner-only, like every route under `/v1/sessions/`.
pub const SESSION_STATUS_TAIL: &str = "status";
pub const SESSION_MODES_TAIL: &str = "modes";
/// The queue read, `PATH_SESSIONS/<model id>/queue`, and the named take-back one segment
/// deeper: `PATH_SESSIONS/<model id>/queue/<row id>`.
pub const SESSION_QUEUE_TAIL: &str = "queue";
/// The fence a steered delivery is announced in, one line at the top of the completion.
pub use letibot_wire::fence::DELIVERY as DELIVERY_FENCE;
/// The box's rooms, for a chat: the list, and the one stream that is not a room's own path.
pub const PATH_ROOMS: &str = "/v1/rooms";
pub const PATH_ROOMS_EVENTS: &str = "/v1/rooms/events";
pub const PATH_ROOMS_WHO: &str = "/v1/rooms/who";
/// Every pinned `announce` across the operator's rooms: the banners a chat draws until unpinned.
pub const PATH_ROOMS_ANNOUNCEMENTS: &str = "/v1/rooms/announcements";
/// The seats routes - the list, each seat's board and DM thread, and the live stream.
pub const PATH_SEATS: &str = "/v1/seats";
pub const PATH_SEATS_EVENTS: &str = "/v1/seats/events";
pub const SEAT_TODOS_TAIL: &str = "/todos";
/// The operator's answer to a row's question on a seat's board: the act the TUI's card performs.
pub const SEAT_TODO_ANSWER_TAIL: &str = "/todos/answer";
pub const SEAT_MESSAGES_TAIL: &str = "/messages";
/// The caller's own room read marks, kept here so every device of one account agrees.
pub const PATH_ROOMS_READ: &str = "/v1/rooms/read";
/// The coordinator's blob store: `POST` one picture, `GET …/{id}` its bytes.
pub const PATH_ROOMS_BLOBS: &str = "/v1/rooms/blobs";
/// Everything on this box waiting on the operator, in one list.
pub const PATH_ATTENTION: &str = "/v1/attention";
/// `PATH_ROOMS/<room>/` + this tail. A room id holds a `/` (`project/<key>`), so the room is
/// whatever stands between the two, percent-encoded or not.
pub const ROOM_MESSAGES_TAIL: &str = "/messages";
pub const SESSION_HISTORY_TAIL: &str = "history";
/// The rows one history page holds when the chat does not say, and the most it may ask for. A
/// screenful above a composer is the unit; the ceiling bounds one store read and one response.
pub const HISTORY_LIMIT_DEFAULT: u32 = 50;
pub const HISTORY_LIMIT_MAX: u32 = 200;
/// The children list, and one child's page hung under it: `children/<child id>/transcript`.
pub const SESSION_CHILDREN_TAIL: &str = "children";
pub const CHILD_TRANSCRIPT_TAIL: &str = "transcript";
/// The session's todo board, read and written by the person who owns the session.
pub const SESSION_TODOS_TAIL: &str = "todos";
/// A session's own model and mode routes, each `PATH_SESSIONS/<model id>/` + this tail.
pub const SESSION_MODELS_TAIL: &str = "models";
pub const SESSION_MODEL_TAIL: &str = "model";
pub const SESSION_MODE_TAIL: &str = "mode";
/// The page's word about whether a person is looking at this conversation, which is what
/// decides which of the box's server queues its next model request joins.
pub const SESSION_VISIBILITY_TAIL: &str = "visibility";

/// How many rows one page of a child's conversation carries when the caller names no `limit`, and
/// the most it may ask for: a child that ran an hour has thousands of rows, and this server holds
/// the daemon's whole read in memory to cut the page from it.
pub const CHILD_PAGE_DEFAULT: usize = 50;
pub const CHILD_PAGE_MAX: usize = 200;
/// How much text one row of a child's page carries. A tool call's own output is bounded by
/// [`TOOL_OUTPUT_LIMIT`]; this is the bound on the words around it.
pub const CHILD_TEXT_LIMIT: usize = 4000;
/// How much of a child's last answer the list keeps: the pane's subtitle is one line.
pub const CHILD_PREVIEW_CHARS: usize = 200;

/// How long the board routes wait for the daemon's answer to a read or a write. Both are answered
/// off the queue, so this is a round trip and not a person's pause.
pub const BOARD_PATIENCE: Duration = Duration::from_secs(10);

/// The L3 version and floor, from the contract crate every head reads.
pub use letibot_wire::{HEAD_API_OLDEST_CLIENT, HEAD_API_PROTOCOL};

/// `GET /v1/info`: what this box speaks, for a client that has to know before it starts
/// (`docs/protocol/versioning.md` PROPOSED 1, Q15). Unauthenticated - it names no session.
pub const PATH_INFO: &str = "/v1/info";
/// The RFC 9728 protected-resource metadata, and the RFC 8414 authorization-server metadata
/// (`docs/protocol/auth.md` Discovery). Unauthenticated by their own specs: the reader is a client
/// that has no token yet.
pub const PATH_WK_PR: &str = "/.well-known/oauth-protected-resource";
pub const PATH_WK_AS: &str = "/.well-known/oauth-authorization-server";

mod attention;
pub mod capability;
pub mod claude_code;
mod earlier_names;
pub mod folder_check;
pub mod hub;
pub mod known_issues;
pub mod marks;
pub mod notices;
pub mod packages;
pub mod pair;
mod progress;
pub mod projects;
pub mod read_marks;
pub mod reply;
pub mod rooms;
pub mod seats;
pub mod term;

/// Device-code pairing: a LibreChat account links itself to a token without copying one across.
/// The client-facing half needs no bearer (the device secret is the credential); the operator half
/// — lookup, approve, deny, links, revoke — needs the operator secret the server writes into
/// `head-api.json` beside its address and token file.
pub const PATH_PAIR_START: &str = "/v1/pair/start";
pub const PATH_PAIR_POLL: &str = "/v1/pair/poll";
pub const PATH_PAIR_CANCEL: &str = "/v1/pair/cancel";
pub const PATH_OPERATOR_LOOKUP: &str = "/v1/operator/pair/lookup";
pub const PATH_OPERATOR_APPROVE: &str = "/v1/operator/pair/approve";
pub const PATH_OPERATOR_DENY: &str = "/v1/operator/pair/deny";
pub const PATH_OPERATOR_LINKS: &str = "/v1/operator/links";
pub const PATH_OPERATOR_REVOKE: &str = "/v1/operator/revoke";

/// The identity the watch head of an exposed session attaches under: it is a deciding head so a
/// card raised with no LibreChat request attached is posed at all, and it never answers one.
pub const WATCH_IDENTITY: &str = "head-api-watch";

/// How often the watch supervisor looks for newly exposed sessions and dropped watches.
const WATCH_SCAN: Duration = Duration::from_millis(500);

/// How often a quiet watch checks its stop flag.
const WATCH_TICK: Duration = Duration::from_millis(500);

/// How long a failed notify is waited out at most, after the first backoff doubles.
const LONGEST_BACKOFF: Duration = Duration::from_secs(8);

/// The identity prefix each token's label is recorded under.
pub const IDENTITY_PREFIX: &str = "librechat";

/// The identity the head a request attaches under: its token's label under this front's prefix,
/// added ONCE. A token paired through `/login chat` is stored under `librechat:<account>` already
/// ([`pair::label_for`]), so prefixing it again spells the handle `librechat:librechat:<account>`.
/// A handle is what a peer's line is signed with, so a doubled prefix is the person's words filed
/// under somebody else's name.
pub fn head_identity(label: &str) -> String {
    let label = label.trim();
    if label.starts_with(pair::LABEL_PREFIX) {
        label.to_string()
    } else {
        format!("{IDENTITY_PREFIX}:{label}")
    }
}

/// The head kind this server attaches as: `chat`, a person's own window, not the bridge's `remote`
/// seat. One word in `letibot_sessionlog::peer`, because the daemon's role table and the queue's
/// priority reading have to agree on it. Still the operator's connection (`Role::of`).
pub const HEAD_KIND: &str = letibot_sessionlog::peer::CHAT_HEAD_KIND;

/// How often a quiet stream sends a comment so a vanished client is noticed before the turn ends.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

/// The longest value `POST /v1/cards/secret` takes. A password, a passphrase and an API key all
/// fit well inside it; past it the body is not an answer to this card, and refusing it keeps a
/// stray blob out of the one frame that carries the value.
pub const SECRET_VALUE_MAX: usize = 1024;

/// How long the secret route waits for the daemon to say whether the value landed. The settle is
/// published the instant the frame is handled, so this is a round trip and not a person's pause.
const SECRET_SETTLE_PATIENCE: Duration = Duration::from_millis(1000);

/// How long one completion stream follows a turn. A session turn can run for a long time; past
/// this the stream ends on a `turn_continues` notice and the head detaches, never interrupting.
pub const TURN_PATIENCE: Duration = Duration::from_secs(30 * 60);

/// How long a completion may go without a first token (or before the prompt's own row is
/// seen) before the stream ends with an error, so a stuck model endpoint does not hold the stream
/// for the whole of [`TURN_PATIENCE`].
pub const FIRST_TOKEN_PATIENCE: Duration = Duration::from_secs(120);

/// How long `/stop` waits for the turn's terminal event.
pub const STOP_PATIENCE: Duration = Duration::from_secs(60);
/// How long the verb route waits for the daemon's reply to a line before it says so.
pub const VERB_PATIENCE: Duration = Duration::from_secs(30);
/// How long the queue routes wait for the daemon's answer. Both are reads the daemon answers
/// on the spot - a queue read off its own lock, a take-back at submit - so this bounds a
/// wedged daemon, not a person's pause.
pub const QUEUE_PATIENCE: Duration = Duration::from_secs(5);

/// How long the model and mode routes wait for the daemon's answer to the frame or line they
/// sent - the patience the bridge gives a `/models` reply, so a session whose worker is still
/// opening is waited for rather than reported silent.
pub const SAID_PATIENCE: Duration = crate::head::MODEL_PATIENCE;

/// How long a consent ask waits for the daemon's refusal before it is taken as posed. The
/// daemon says `no head to confirm on` at once; a posed ask is a person's to answer, later.
const CONSENT_PATIENCE: Duration = Duration::from_millis(1500);

/// How long the settings read keeps re-asking for a frame that names the `model` row. The
/// answer is the snapshot the harness last published and the fresh rows arrive a beat later, so an
/// empty frame is not an answer; a session that has named nothing in this long is not going to.
const SETTINGS_PATIENCE: Duration = Duration::from_secs(10);

/// How long one settings ask waits before the read asks again. A frame the daemon pushes
/// because a file moved under the session arrives on the same channel and counts as an answer.
const SETTINGS_ASK: Duration = Duration::from_millis(500);

/// How long the posed ask's own watcher waits for the daemon's settle. The daemon's own
/// confirmation has a deadline and settles `nobody` when it passes, so this is the backstop for a
/// session that died with the card still up.
const CONSENT_SETTLE_PATIENCE: Duration = Duration::from_secs(150);

/// The head that waits out a posed confirmation is not a chat's; it answers nothing and is
/// named so a session log says which connection held the ask.
const CONSENT_WATCH_IDENTITY: &str = "head-api-consent";

/// The one point this server recognises by name, because it is the one the daemon will not
/// move on a program's word: the literal, as the daemon's `mode` row spells it.
const ALLOW_ALL: &str = "allow-all";

/// One bearer token and the label that names its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub label: String,
    pub token: String,
    /// The `YYYY-MM-DD` date the line was written, when it carries one: `/login chat` writes it so
    /// the listing has dates to show. A hand-written line has none.
    pub created: Option<String>,
    /// The operator's `owner` marker: only a line that carries it may list, start or wake sessions.
    pub owner: bool,
    /// A trailing `scope=a,b` narrows what the line may do. Absent keeps everything it had.
    pub scopes: Option<Vec<String>>,
    /// A trailing `sessions=a,b`: the session ids or model names a line without `owner` may reach,
    /// `*` for every exposed one. An owner line reaches every session and ignores it.
    pub shares: Vec<String>,
}

/// The scope a token needs for a session's media and blob bytes: a narrowing of reading the
/// session, so a line with `scope=` and without it may read transcripts and not pictures.
pub const SCOPE_MEDIA_READ: &str = "media:read";

/// Where `letibot-mcp head-api` binds and where its bearer tokens come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub listen: Option<SocketAddr>,
    pub token_file: Option<PathBuf>,
    /// Where `POST /api/letibot/notify` waits; with `--notify-token-file` turns notifications on.
    pub notify_url: Option<String>,
    /// The shared secret's file, 0600; its contents are never printed.
    pub notify_token_file: Option<PathBuf>,
    /// Where the runtime record goes (`head-api.json`: listen address, token file, operator
    /// secret); `None` takes the data directory's own.
    pub state_file: Option<PathBuf>,
    /// How long a completion waits for a first token before ending with an error; `None`
    /// keeps [`FIRST_TOKEN_PATIENCE`].
    pub first_token: Option<Duration>,
    /// `--term`: serve `GET /v1/term` to owner tokens. Off by default.
    pub term: bool,
}

/// `head-api --listen ADDR:PORT --token-file PATH [--notify-url URL --notify-token-file PATH]`.
/// The two base flags are `web`'s spelling (`--listen` needs `--token-file`); the notify pair goes
/// together or not at all.
pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut listen: Option<SocketAddr> = None;
    let mut token_file: Option<PathBuf> = None;
    let mut notify_url: Option<String> = None;
    let mut notify_token_file: Option<PathBuf> = None;
    let mut state_file: Option<PathBuf> = None;
    let mut first_token: Option<Duration> = None;
    let mut term = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--listen" => {
                let raw = it.next().ok_or("--listen wants an address (`ADDR:PORT`)")?;
                let addr: SocketAddr = raw.parse().map_err(|e| {
                    format!(
                        "--listen {raw}: {e}; it is `ADDR:PORT`, as 4 numbers or a [v6] literal"
                    )
                })?;
                listen = Some(addr);
            }
            "--token-file" => {
                token_file = Some(PathBuf::from(it.next().ok_or("--token-file wants a path")?))
            }
            "--notify-url" => {
                notify_url = Some(
                    it.next()
                        .ok_or("--notify-url wants `http://HOST:PORT/PATH`")?
                        .to_string(),
                )
            }
            "--notify-token-file" => {
                notify_token_file = Some(PathBuf::from(
                    it.next().ok_or("--notify-token-file wants a path")?,
                ))
            }
            "--state-file" => {
                state_file = Some(PathBuf::from(it.next().ok_or("--state-file wants a path")?))
            }
            "--first-token-seconds" => {
                let n: u64 = it
                    .next()
                    .ok_or("--first-token-seconds wants a number of seconds")?
                    .parse()
                    .map_err(|e| format!("--first-token-seconds: {e}"))?;
                if n == 0 {
                    return Err("--first-token-seconds must be at least 1".into());
                }
                first_token = Some(Duration::from_secs(n));
            }
            "--term" => term = true,
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if listen.is_some() && token_file.is_none() {
        return Err(
            "`--listen` serves HTTP to whoever can reach the address, so it needs `--token-file PATH` \
             (a file only you may read, mode 0600, holding the bearer token)"
                .into(),
        );
    }
    if listen.is_none() && token_file.is_some() {
        return Err(
            "`--token-file` is for `--listen`: without it this is MCP over stdio, where the client \
             is already the process that started it"
                .into(),
        );
    }
    if notify_url.is_some() != notify_token_file.is_some() {
        return Err(
            "`--notify-url` and `--notify-token-file` go together: the URL names LibreChat's notify \
             route and the file holds the shared secret it must present"
                .into(),
        );
    }
    Ok(Options {
        listen,
        token_file,
        notify_url,
        notify_token_file,
        state_file,
        first_token,
        term,
    })
}

/// The notify token from `path`: mode 0600, one non-empty line. No error here ever carries it.
pub fn read_notify_token(path: &Path) -> Result<String, String> {
    read_secret_file(path, "--notify-token-file")
}

/// A one-line secret from `path`: mode 0600, not empty. No error here ever carries it; `what`
/// names the file in them.
pub fn read_secret_file(path: &Path, what: &str) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{what} {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{what} {}: not a regular file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{what} {}: mode {mode:04o}, and a file holding a shared secret must \
                 be 0600 so no other user can read it (`chmod 600 {}`)",
                path.display(),
                path.display()
            ));
        }
    }
    let token = std::fs::read_to_string(path)
        .map_err(|e| format!("{what} {}: {e}", path.display()))?
        .trim()
        .to_string();
    if token.is_empty() {
        return Err(format!(
            "{what} {}: the file is empty, so nothing could be authenticated",
            path.display()
        ));
    }
    Ok(token)
}

/// Where LibreChat's notification route lives and the shared secret it expects. Deliberately not
/// `Debug`: the token must never reach a log line through a formatted value.
#[derive(Clone)]
pub struct Notifier {
    pub url: String,
    token: String,
    endpoint: letibot_http::Endpoint,
    path: String,
    /// The first retry's wait; each later retry doubles it up to [`LONGEST_BACKOFF`].
    backoff: Duration,
}

/// How many times one notice is posted before it is given up on: the first try and four retries.
const NOTIFY_ATTEMPTS: u32 = 5;

impl Notifier {
    pub fn new(url: &str, token: &str) -> Result<Notifier, String> {
        let (mut endpoint, path) = split_url(url)?;
        endpoint.connect_timeout = Duration::from_secs(3);
        endpoint.read_timeout = Duration::from_secs(10);
        Ok(Notifier {
            url: url.to_string(),
            token: token.to_string(),
            endpoint,
            path,
            backoff: Duration::from_millis(500),
        })
    }

    /// A shorter first wait, for tests that must not sit out the production backoff.
    pub fn with_backoff(mut self, backoff: Duration) -> Notifier {
        self.backoff = backoff;
        self
    }

    /// One POST, no retry. `Ok` is any 2xx; the error's `bool` says whether another try could.
    fn post_once(&self, body: &std::sync::Arc<serde_json::Value>) -> Result<(), (bool, String)> {
        let json = body.to_string();
        let auth = format!("Bearer {}", self.token);
        let headers = [
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("Authorization", auth.as_str()),
        ];
        let req = letibot_http::Request {
            method: "POST",
            path: &self.path,
            headers: &headers,
            body: Some(&json),
        };
        match letibot_http::send(&self.endpoint, req) {
            Ok(b) => {
                let _ = b.read_to_string();
                Ok(())
            }
            Err(letibot_http::HttpError::Status { code, body, .. }) => {
                let retryable = code == 408 || code == 429 || code >= 500;
                let short: String = body.chars().take(200).collect();
                Err((retryable, format!("HTTP {code}: {short}")))
            }
            Err(e) => Err((true, e.to_string())),
        }
    }

    /// Post one notice with backoff. The returned sentence names the URL and the status, never
    /// the secret.
    pub fn post(&self, body: &serde_json::Value) -> Result<(), String> {
        let body = std::sync::Arc::new(body.clone());
        let mut delay = self.backoff;
        let mut last = String::new();
        for attempt in 1..=NOTIFY_ATTEMPTS {
            match self.post_once(&body) {
                Ok(()) => return Ok(()),
                Err((retryable, why)) => {
                    last = why;
                    if !retryable || attempt == NOTIFY_ATTEMPTS {
                        break;
                    }
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(LONGEST_BACKOFF);
                }
            }
        }
        Err(format!("{}: {last}", self.url))
    }
}

/// `http://HOST:PORT/PATH` split for `letibot_http::Endpoint`, which speaks HOST:PORT and a path
/// separately.
fn split_url(url: &str) -> Result<(letibot_http::Endpoint, String), String> {
    let rest = url
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| format!("`{url}` is not an http:// URL"))?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(format!("`{url}` has no host"));
    }
    let ep = letibot_http::Endpoint::parse(authority)?;
    Ok((ep, path))
}

/// Whether `s` is a `YYYY-MM-DD` date, the optional third field a paired line carries.
fn valid_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..].iter().all(u8::is_ascii_digit)
}

/// The shortest token the one-field `label:token` spelling accepts.
const MIN_JOINED_TOKEN: usize = 32;

/// Parse a token file's text: one `<label> <token>` per line, optional `YYYY-MM-DD` and `owner`
/// fields after it, `#` comments and blank lines skipped. Every message names the line and never
/// the token.
fn parse_tokens(path: &Path, text: &str, empty_ok: bool) -> Result<Vec<Token>, String> {
    let mut out: Vec<Token> = Vec::new();
    for (at, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let n = at + 1;
        let mut words: Vec<&str> = line.split_whitespace().collect();
        let list = |l: &str| {
            l.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let mut scopes: Option<Vec<String>> = None;
        let mut shares: Vec<String> = Vec::new();
        // The two trailing keyed fields, in either order, each at most once.
        while let Some(last) = words.last().copied() {
            if let Some(l) = last.strip_prefix("scope=")
                && scopes.is_none()
            {
                scopes = Some(list(l));
            } else if let Some(l) = last.strip_prefix("sessions=")
                && shares.is_empty()
            {
                shares = list(l);
            } else {
                break;
            }
            words.pop();
        }
        let parsed: Option<(&str, &str, Option<&str>, bool)> = match words.as_slice() {
            [label, token] => Some((label, token, None, false)),
            [label, token, "owner"] => Some((label, token, None, true)),
            [label, token, day] if valid_day(day) => Some((label, token, Some(day), false)),
            [label, token, day, "owner"] if valid_day(day) => Some((label, token, Some(day), true)),
            // `label:token` is one field: a colon is the other spelling of the separator.
            [one] => one.split_once(':').map(|(a, b)| (a, b, None, false)),
            _ => None,
        };
        // A one-word line may be a bare label typed by mistake (`librechat:kid`); read it as a
        // token only when what follows the colon is long enough not to be a word.
        if let ([_], Some((_, token, _, _))) = (words.as_slice(), parsed)
            && token.chars().count() < MIN_JOINED_TOKEN
        {
            return Err(format!(
                "{}:{n}: a one-field `label:token` line needs a token of at least \
                 {MIN_JOINED_TOKEN} characters; write `<label> <token>` for a shorter one",
                path.display()
            ));
        }
        let Some((first, second, created, owner)) = parsed else {
            return Err(format!(
                "{}:{n}: a token line is `<label> <token>` with an optional `YYYY-MM-DD` date and \
                 then `owner` (one label, one token, no spaces)",
                path.display()
            ));
        };
        let label = first.trim_end_matches(':').to_string();
        if label.is_empty() || label.chars().any(char::is_control) {
            return Err(format!(
                "{}:{n}: the label is empty or has a control character",
                path.display()
            ));
        }
        if out.iter().any(|t| t.token == second) {
            return Err(format!(
                "{}:{n}: this token appears twice; one token has one label and one source",
                path.display()
            ));
        }
        out.push(Token {
            label,
            token: second.to_string(),
            created: created.map(str::to_string),
            owner,
            scopes,
            shares,
        });
    }
    if out.is_empty() && !empty_ok {
        return Err(format!(
            "{}: no tokens; write one `<label> <token>` per line",
            path.display()
        ));
    }
    Ok(out)
}

/// Parse the token file: one `<label> <token>` per line, `#` comments and blank lines skipped.
/// Every message names the line and never the token.
pub fn read_tokens(path: &Path) -> Result<Vec<Token>, String> {
    let text = crate::web::token_file_text(path)?;
    parse_tokens(path, &text, false)
}

/// The settings the server's token book is read from: the file it reloads and its last reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    mtime_ns: i128,
    ino: u64,
}

fn file_stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(Stamp {
            len: meta.len(),
            mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
            ino: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i128)
            .unwrap_or(0);
        Some(Stamp {
            len: meta.len(),
            mtime_ns,
            ino: 0,
        })
    }
}

/// The bearer tokens, read from the file again whenever it changed on disk: `/login chat` adds a
/// line and `/logout chat` removes one, and the server answers with the file as it is now without
/// a restart. A malformed edit keeps the last good reading and is said once.
struct TokenBook {
    path: Option<PathBuf>,
    state: std::sync::Mutex<TokenState>,
}

struct TokenState {
    tokens: Vec<Token>,
    stamp: Option<Stamp>,
    warned: Option<String>,
}

impl TokenBook {
    fn new(tokens: Vec<Token>, path: Option<PathBuf>) -> TokenBook {
        let stamp = path.as_deref().and_then(file_stamp);
        TokenBook {
            path,
            state: std::sync::Mutex::new(TokenState {
                tokens,
                stamp,
                warned: None,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TokenState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Re-read the file when its stamp moved. The caller holds the lock.
    fn refresh(&self, g: &mut TokenState) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        let stamp = file_stamp(path);
        if stamp == g.stamp {
            return;
        }
        g.stamp = stamp;
        let read =
            crate::web::token_file_text(path).and_then(|text| parse_tokens(path, &text, true));
        match read {
            Ok(tokens) => {
                g.tokens = tokens;
                g.warned = None;
            }
            Err(why) => {
                if g.warned.as_deref() != Some(why.as_str()) {
                    eprintln!("letibot-mcp head-api: keeping the last token list: {why}");
                    g.warned = Some(why);
                }
            }
        }
    }

    /// The label of the token `given` equals, in constant time per entry, as the file reads now.
    fn authorize(&self, given: &str) -> Option<(String, bool)> {
        if given.is_empty() {
            return None;
        }
        let mut g = self.lock();
        self.refresh(&mut g);
        let mut found: Option<(String, bool)> = None;
        for t in &g.tokens {
            if crate::browser::same(given.as_bytes(), t.token.as_bytes()) {
                found = Some((t.label.clone(), t.owner));
            }
        }
        found
    }

    /// Whether the token `given` may use `scope`: a line with no `scope=` may use every one.
    fn allows(&self, given: &str, scope: &str) -> bool {
        let mut g = self.lock();
        self.refresh(&mut g);
        g.tokens
            .iter()
            .find(|t| crate::browser::same(given.as_bytes(), t.token.as_bytes()))
            .is_some_and(|t| {
                t.scopes
                    .as_ref()
                    .is_none_or(|s| s.iter().any(|have| have == scope))
            })
    }

    /// The tokens as the file reads now.
    fn snapshot(&self) -> Vec<Token> {
        let mut g = self.lock();
        self.refresh(&mut g);
        g.tokens.clone()
    }

    /// Add one `<label> <token> <day>` line, mode 0600, and answer with the file as written.
    fn append(&self, label: &str, token: &str, created: &str) -> Result<(), String> {
        let path = self
            .path
            .as_deref()
            .ok_or("this server holds no token file to write")?;
        let mut g = self.lock();
        self.refresh(&mut g);
        let mut next = g.tokens.clone();
        next.push(Token {
            label: label.to_string(),
            token: token.to_string(),
            created: Some(created.to_string()),
            owner: false,
            scopes: None,
            shares: Vec::new(),
        });
        write_token_file(path, &next)?;
        g.tokens = next;
        g.stamp = file_stamp(path);
        g.warned = None;
        Ok(())
    }

    /// Remove the one line holding `token` (a rolled-back approval).
    fn remove_token(&self, token: &str) -> Result<usize, String> {
        let path = self
            .path
            .as_deref()
            .ok_or("this server holds no token file to write")?;
        let mut g = self.lock();
        self.refresh(&mut g);
        let before = g.tokens.len();
        let next: Vec<Token> = g
            .tokens
            .iter()
            .filter(|t| !crate::browser::same(t.token.as_bytes(), token.as_bytes()))
            .cloned()
            .collect();
        if next.len() == before {
            return Ok(0);
        }
        write_token_file(path, &next)?;
        g.tokens = next;
        g.stamp = file_stamp(path);
        g.warned = None;
        Ok(before - g.tokens.len())
    }

    /// Remove every line whose label is `wanted` (or `librechat:<wanted>`), answering with the
    /// labels that went.
    fn remove_label(&self, wanted: &str) -> Result<Vec<String>, String> {
        let path = self
            .path
            .as_deref()
            .ok_or("this server holds no token file to write")?;
        let mut g = self.lock();
        self.refresh(&mut g);
        let prefixed = format!("{}{wanted}", pair::LABEL_PREFIX);
        let matches = |label: &str| label == wanted || label == prefixed;
        let mut gone: Vec<String> = Vec::new();
        let mut next: Vec<Token> = Vec::new();
        for t in g.tokens.clone() {
            if matches(&t.label) {
                if !gone.contains(&t.label) {
                    gone.push(t.label.clone());
                }
            } else {
                next.push(t);
            }
        }
        if gone.is_empty() {
            return Ok(Vec::new());
        }
        write_token_file(path, &next)?;
        g.tokens = next;
        g.stamp = file_stamp(path);
        g.warned = None;
        Ok(gone)
    }
}

/// Write a token file whole and privately: the temporary name is in the same directory so the
/// rename is atomic, and the mode is 0600 before a byte is written.
fn write_token_file(path: &Path, tokens: &[Token]) -> Result<(), String> {
    let mut text = String::new();
    for t in tokens {
        match (&t.created, t.owner) {
            (Some(day), true) => text.push_str(&format!("{} {} {day} owner", t.label, t.token)),
            (Some(day), false) => text.push_str(&format!("{} {} {day}", t.label, t.token)),
            (None, true) => text.push_str(&format!("{} {} owner", t.label, t.token)),
            (None, false) => text.push_str(&format!("{} {}", t.label, t.token)),
        }
        if let Some(scopes) = &t.scopes {
            text.push_str(&format!(" scope={}", scopes.join(",")));
        }
        if !t.shares.is_empty() {
            text.push_str(&format!(" sessions={}", t.shares.join(",")));
        }
        text.push('\n');
    }
    write_private(path, &text)
}

/// Replace `path` with `text`, mode 0600, by a temporary name beside it: never half a file, never
/// a world-readable secret.
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tokens");
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        f.write_all(text.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })?;
    Ok(())
}

/// The runtime record the local daemon's `/login chat` reads (`head-api.json`): where this server
/// answers, which token file it owns, and the operator secret its operator routes require. Mode
/// 0600; the secret is never printed by anything here.
pub fn write_state_file(
    path: &Path,
    listen: &str,
    token_file: &Path,
    operator_secret: &str,
) -> Result<(), String> {
    let body = json!({
        "listen": listen,
        "token_file": token_file.display().to_string(),
        "operator_secret": operator_secret,
        "pid": std::process::id(),
    });
    write_private(path, &format!("{body}\n"))
}

/// One attached head and the snapshot the attach answered with.
struct Live {
    /// The session this head is in. The daemon answers a board read for the connection's own
    /// session and names it back, which is the only check that it is the one that was asked for.
    session: String,
    client: HeadClient,
    rx: Receiver<Inbound>,
    open: Vec<OpenDecision>,
    /// The value asks open as of the attach. Never a value - the daemon holds the ask here
    /// and the value on a channel it owns.
    secrets: Vec<OpenSecretAsk>,
    /// A turn still in flight, including a round's tool calls (the hub's rule).
    turn_in_flight: bool,
    /// That turn's round had produced nothing as of the attach.
    before_first_output: bool,
    /// The turn running as of the attach, by the daemon's id for it: what an interrupt stops.
    running: Option<String>,
    /// The daemon's own protocol version, read off its `Hello`: the door the queue routes
    /// check before asking it anything they cannot ask of an older daemon (93).
    proto: u32,
    /// The hub's name for this head. A consent ask's card id is this head plus the ask's own
    /// request id (`Harness::ask_mode_confirm`), so the route that asks can name the card.
    head_id: String,
    /// The session's seq at the attach. An event at or below it is the log replayed to a new
    /// head, never an answer to a frame this head sent.
    baseline: u64,
    /// What the daemon last said the session is waiting on, for the deadline notice.
    activity: Activity,
    /// The turn a row this stream announces belongs to, as history names it, and where the
    /// snapshot's last row left the boundary: seeded from the snapshot by the same reading the
    /// replay makes, so a follow-on's first row names the turn it joined and a wake opens its own.
    turn: Option<String>,
    boundary: Boundary,
    /// What the attach snapshot said the running turn was doing, for the server's `progress` row.
    progress: progress::Fold,
    detached: bool,
}

impl Live {
    fn detach(&mut self) {
        if !self.detached {
            self.detached = true;
            let _ = self.client.detach();
        }
    }

    /// The session's settings rows, the ones a TUI's picker draws - asked for over the
    /// `Settings` frame and read back off this connection. The answer is the snapshot the harness
    /// last published, EMPTY before that publish and repushed a beat later, so this asks again
    /// until a frame names the `model` row and keeps the last frame that did.
    fn settings(&mut self) -> Result<Vec<SettingRow>, String> {
        let deadline = Instant::now() + SETTINGS_PATIENCE;
        let mut last: Option<Vec<SettingRow>> = None;
        loop {
            self.client
                .settings()
                .map_err(|e| format!("could not ask for the session's rows: {e}"))?;
            if let Some(rows) = self.frames_until(SETTINGS_ASK, |frame| match frame {
                ServerFrame::Settings { rows } => Some(rows.clone()),
                _ => None,
            })? {
                let named = rows
                    .iter()
                    .any(|r| r.key == MODEL_KEY && !r.value.is_empty());
                last = Some(rows);
                if named {
                    break;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        last.ok_or_else(|| {
            format!("the daemon is up but answered no `Settings` within {SETTINGS_PATIENCE:?}")
        })
    }

    /// Frames until `of` takes one, up to `patience`. Every frame on the way is acked or
    /// weighed by [`Live::heard`]. `Ok(None)` is a window in which nothing answered.
    fn frames_until<T>(
        &mut self,
        patience: Duration,
        of: impl Fn(&ServerFrame) -> Option<T>,
    ) -> Result<Option<T>, String> {
        let deadline = Instant::now() + patience;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            match self.rx.recv_timeout(left) {
                Ok(Inbound::Frame(frame)) => {
                    self.heard(&frame)?;
                    if let Some(taken) = of(&frame) {
                        return Ok(Some(taken));
                    }
                }
                Ok(Inbound::Unreadable(_)) => {}
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("the daemon closed this head's frame feed".into());
                }
            }
        }
    }

    /// One frame this head was not waiting for: an event is acked, a `Bye` ends the read.
    fn heard(&mut self, frame: &ServerFrame) -> Result<(), String> {
        if let ServerFrame::Event(env) = frame {
            let _ = self.client.ack(Ack {
                seq: env.seq,
                rendered: 1,
                filtered: 0,
            });
        }
        if matches!(frame, ServerFrame::Bye { .. }) {
            return Err("the daemon closed this connection".into());
        }
        Ok(())
    }

    /// The daemon's answer to the `/` line this head sent, as `Ok(Ok(said))` for its yes and
    /// `Ok(Err(why))` for its no. A `/models` line asked of a running turn has a SECOND answer and
    /// no slash reply (`harness/hub_io::switch_asked`): the round in flight says the pending line,
    /// or refuses it, and the sentence names the model the line asked for.
    fn line_said(&mut self, line: &str, request: &str) -> Result<Result<String, String>, String> {
        let target = line
            .strip_prefix("models ")
            .and_then(|rest| rest.split_whitespace().next());
        let baseline = self.baseline;
        self.frames_until(SAID_PATIENCE, |frame| match frame {
            ServerFrame::Event(env) if env.seq > baseline => match &env.event {
                SessionEvent::Warning { code, detail, .. } => {
                    // The slash pair is the answer a line between turns gets; the switch pair is the
                    // answer the same line gets while a round is in flight, which has no slash
                    // reply at all. Both are the daemon's yes or no to THIS line.
                    let ok = letibot_sessionlog::slash_verdict(code).or_else(|| switch_verdict(code))?;
                    if code == "slash" || code == "slash_refused" {
                        let said = SlashSaid::of(detail, ok);
                        return (said.line == line)
                            .then_some(if ok { Ok(said.said) } else { Err(said.said) });
                    }
                    let about = target.is_none_or(|t| detail.contains(t));
                    about.then_some(if ok { Ok(detail.clone()) } else { Err(detail.clone()) })
                }
                _ => None,
            },
            ServerFrame::Rejected {
                client_request_id,
                reason,
                ..
            } if client_request_id == request => Some(Err(reason.clone())),
            _ => None,
        })?
        .ok_or_else(|| {
            format!(
                "the daemon is up but its session did not answer `/{line}` within {SAID_PATIENCE:?}; \
                 the line was sent once and may still apply"
            )
        })
    }

    /// The daemon's answer to a mode frame this head sent: `mode_set` is its yes, and a
    /// refusal is `mode_set_refused`, `mode_unknown` or the frame's own `Rejected`. The warning
    /// carries no echo to tie it to this line, so the attach seq is what keeps a replayed one out.
    fn mode_said(&mut self, request: &str) -> Result<Result<String, String>, String> {
        let baseline = self.baseline;
        self.frames_until(SAID_PATIENCE, |frame| match frame {
            ServerFrame::Event(env) if env.seq > baseline => match &env.event {
                SessionEvent::Warning { code, detail, .. } => match code.as_str() {
                    "mode_set" => Some(Ok(detail.clone())),
                    "mode_set_refused" | "mode_unknown" => Some(Err(detail.clone())),
                    _ => None,
                },
                _ => None,
            },
            ServerFrame::Rejected {
                client_request_id,
                reason,
                ..
            } if client_request_id == request => Some(Err(reason.clone())),
            _ => None,
        })?
        .ok_or_else(|| {
            format!(
                "the daemon is up but did not answer the mode frame within {SAID_PATIENCE:?}; the \
                 frame was sent once and may still apply"
            )
        })
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Attach as a head that may prompt and decide, with the full snapshot: the open cards, the
/// running turn and the session's own name come back in `Hello`.
fn attach_live(socket: &Path, session: &str, identity: &str) -> Result<Live, String> {
    attach_live_as(socket, session, identity, false)
}

/// [`attach_live`] for a person's card answer: `owner` declares that the token is an owner's,
/// without which the daemon bounds the answer's typed rule.
fn attach_live_as(
    socket: &Path,
    session: &str,
    identity: &str,
    owner: bool,
) -> Result<Live, String> {
    let mut features = vec![FEATURE_QUEUE_PROMPT.to_string()];
    if owner {
        features.push(letibot_sessionlog::protocol::FEATURE_OWNER_TOKEN.to_string());
    }
    let caps = Caps {
        can_decide: true,
        row_bodies: true,
        features,
        ..Caps::default()
    };
    let (client, hello, reader) = HeadClient::attach(socket, session, 0, HEAD_KIND, identity, caps)
        .map_err(|e| format!("could not attach to {session}: {e}"))?;
    let ServerFrame::Hello {
        head_id,
        snapshot,
        protocol_version,
        ..
    } = hello
    else {
        return Err(format!(
            "attach to {session} answered {hello:?}, not a Hello"
        ));
    };
    let baseline = snapshot.as_ref().map(|s| s.seq).unwrap_or(0);
    let (turn, boundary) = snapshot
        .as_ref()
        .map(|s| snapshot_turn(s))
        .unwrap_or((None, Boundary::Start));
    let before_first_output = snapshot
        .as_ref()
        .and_then(|s| s.turn.as_ref())
        .is_some_and(|t| t.before_first_output());
    let (open, secrets, turn_in_flight, running, activity) = match &snapshot {
        Some(s) => (
            s.open_decisions.clone(),
            s.open_secrets.clone(),
            turn_in_flight(s),
            running_turn(s),
            s.activity.clone(),
        ),
        None => (Vec::new(), Vec::new(), false, None, Activity::Quiet),
    };
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("head-api-pump".into())
        .spawn(move || pump(reader, tx))
        .map_err(|e| format!("no thread to read {session}'s frames: {e}"))?;
    Ok(Live {
        session: session.to_string(),
        client,
        rx,
        open,
        secrets,
        turn_in_flight,
        before_first_output,
        running,
        proto: protocol_version,
        head_id,
        baseline,
        activity,
        turn,
        boundary,
        progress: snapshot
            .as_ref()
            .map(|s| progress::Fold::from_snapshot(s))
            .unwrap_or_default(),
        detached: false,
    })
}

/// The turn a follow-on's rows belong to, from the attach snapshot, and where its last row left
/// the boundary: the same reading `history_items_of` makes of the same rows, so a row the stream
/// announces next names the turn history gives it tomorrow.
fn snapshot_turn(snapshot: &Snapshot) -> (Option<String>, Boundary) {
    let mut turns = Turns::default();
    for i in &snapshot.items {
        let Some(item) = &i.item else {
            continue;
        };
        let row = serde_json::to_value(item).ok();
        turns.step(&i.item_id, &i.kind, Some(item), row.as_ref());
    }
    (turns.turn, turns.boundary)
}

/// Where the conversation stands between rows, which is what decides whether the next row opens a
/// turn. Only the conversation moves it: a notice, an offer, a system row or a reasoning row is
/// the session's machinery or a thought, and leaves the boundary where the row before it did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Boundary {
    /// No row of the conversation yet: rows before the first prompt belong to no turn.
    #[default]
    Start,
    /// A finished answer: an assistant row with text and no calls. The turn is over, and the next
    /// thing anybody says to the session starts another.
    Answer,
    /// A `[restart]` or `[reseat]` row: the daemon's own word that it lost or moved the
    /// conversation, after which whatever the session is handed is new work.
    Resumed,
    /// A prompt, a call, a result, a question's card, a delivery inside a running turn.
    Mid,
}

/// The tags the daemon opens its restart and reseat rows with (`harness::restart`,
/// `harness::wall`, the plugin SDK's `readers::reseat`).
const RESUME_TAGS: [&str; 2] = ["[restart]", "[reseat]"];

fn is_resume(text: &str) -> bool {
    RESUME_TAGS.iter().any(|tag| {
        text.trim_start()
            .strip_prefix(tag)
            .is_some_and(|r| r.starts_with(' '))
    })
}

/// Which turn each row belongs to, read row by row: one reading for the replay, the attach
/// snapshot and the live stream. A turn is the operator's prompt and everything the session
/// answers it with - and a wake turn is its own: an agent's or a peer's row (a held batch, a room
/// message, a restart or reseat notice) that follows a finished answer or a restart or reseat
/// opens one, named by its own row. A delivery that lands inside a running turn stays in that
/// turn. Before 2026-12-26 only an operator's prompt moved the turn, so every wake turn inherited
/// the operator's turn id and a chat that groups rows by it merged them into one message and
/// lost the later ones.
#[derive(Debug, Default)]
struct Turns {
    turn: Option<String>,
    boundary: Boundary,
    /// The row just read opened the turn it is named by, as a wake: its item carries `wake`.
    woke: bool,
    /// The row just read was a question's card: the user row right after it is that card's
    /// answer and not a prompt (`history_items_of` folds it into the card's note).
    after_card: bool,
}

impl Turns {
    /// Read one row: `item_id` is `<transcript>.<seq>`, `kind` the stored kind, `item` the row as
    /// the daemon typed it (a stored row this build cannot read has `None`), and `row` the same as
    /// JSON, which is what `history_role` reads a speaker off.
    fn step(
        &mut self,
        item_id: &str,
        kind: &str,
        item: Option<&TranscriptItem>,
        row: Option<&Value>,
    ) {
        self.woke = false;
        let role = row.and_then(|r| history_role(kind, r));
        let answer = std::mem::take(&mut self.after_card) && kind == "user" && role == Some("user");
        if answer {
            // The card's answer: not a prompt, and the turn goes on under the card's turn.
            return;
        }
        match (kind, role) {
            ("user", Some("user")) => self.open(item_id, false, ""),
            ("user", Some("notice"))
                if matches!(self.boundary, Boundary::Answer | Boundary::Resumed) =>
            {
                let text = row.map(row_text).unwrap_or_default();
                self.open(item_id, true, &text);
            }
            ("user", Some("card")) => {
                self.after_card = true;
                self.boundary = Boundary::Mid;
            }
            // The daemon's own reading of a closed turn (`restart::open_turn_began`): an assistant
            // row with no call closes it, whatever its text.
            ("assistant", _) => {
                let calls = match item {
                    Some(TranscriptItem::Assistant { tool_calls, .. }) => Some(tool_calls.len()),
                    None => row.and_then(|r| r["tool_calls"].as_array()).map(Vec::len),
                    _ => None,
                };
                self.boundary = if calls.unwrap_or(1) == 0 {
                    Boundary::Answer
                } else {
                    Boundary::Mid
                };
            }
            ("user" | "tool_result", _) => self.boundary = Boundary::Mid,
            // A notice, an offer, a system row, a thought: the session's machinery, which leaves
            // the boundary where the row before it did.
            _ => {}
        }
    }

    fn open(&mut self, item_id: &str, wake: bool, text: &str) {
        self.turn = turn_of(item_id);
        self.woke = wake;
        self.boundary = if wake && is_resume(text) {
            Boundary::Resumed
        } else {
            Boundary::Mid
        };
    }
}

/// The turn a row belongs to, as a history item names it: `<transcript>#<prompt row seq>`. Both
/// the transcript and the ordinal sit in a row's `item_id`, `<transcript>.<seq>`.
fn turn_of(item_id: &str) -> Option<String> {
    let (transcript, seq) = item_id.rsplit_once('.')?;
    seq.parse::<u64>().ok()?;
    Some(format!("{transcript}#{seq}"))
}

/// Whether a turn is still in flight: a round generating, or a prompt that has not ended with
/// its calls - the hub's `turn_in_flight` rule, read off a snapshot.
fn turn_in_flight(s: &Snapshot) -> bool {
    s.turn.as_ref().is_some_and(|t| match &t.state {
        TurnState::Running => true,
        TurnState::Finished { ends_turn, .. } => {
            !ends_turn
                || t.calls
                    .iter()
                    .any(|c| !matches!(c.state, CallState::Finished { .. }))
        }
        TurnState::Interrupted { .. } | TurnState::Parked { .. } | TurnState::Failed { .. } => {
            false
        }
    })
}

/// The id of the turn in flight, tool calls included: what a steer joins and an interrupt stops.
fn running_turn(s: &Snapshot) -> Option<String> {
    s.turn
        .as_ref()
        .filter(|_| turn_in_flight(s))
        .map(|t| t.turn_id.clone())
}

/// One rung of a permission card's ladder, as the chat reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardOption {
    pub option_id: String,
    pub label: String,
    /// The wire's `OptionKind`: `allow_once`, `allow_session`, `allow_always`, `reject_once`,
    /// `reject_always`.
    pub kind: String,
}

/// A card waiting for an answer, as this server remembers it and renders it to a chat client.
/// Never a child's card or a peer's: both constructors give `None` for those, so a chat
/// neither streams, lists nor pushes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCard {
    pub req_id: String,
    /// `permission` or `question`.
    pub kind: String,
    pub summary: String,
    pub target: String,
    pub options: Vec<CardOption>,
    pub choices: Vec<String>,
    pub options_note: String,
    pub because: String,
    /// Whose card it is, which says where a chat may show it.
    pub owner: CardOwner,
    /// Set on a VALUE card - the ask a program is waiting on. Nothing else in a
    /// `PendingCard` is a value card, and this struct has no field a value could be written into:
    /// head-api never holds one.
    pub value: Option<OpenSecretAsk>,
    /// The oracle's verdict the gate asked for, so a phone approves with the reason the TUI shows.
    pub advice: Option<ModelAdvice>,
}

/// Whose card an open decision on a session is, read off its id and its `subagent` - one
/// reading for the stream, the dock and the push ([`owner_of`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardOwner {
    /// This session raised it (`adj-<session>-…`, `q-<session>-…`, no `subagent`): the only kind a
    /// completion writes into its text, and the dock's own.
    Session,
    /// A board question relayed here (`relay-ask:`, `seat-ask:`): the dock lists it and answers it,
    /// a completion never streams it. The daemon's relay names who asks (`queue_asks::card`,
    /// `seat_asks::card`): `seat` is that seat's printed handle `name@box`, `seat_id` the raw id
    /// the board is keyed by, `board_row` its row's title.
    Board {
        seat: String,
        seat_id: String,
        board_row: String,
    },
    /// A child's card or a peer's: the TUI draws it as a subagent's call, and a chat never sees it.
    Elsewhere,
}

impl CardOwner {
    /// `owner` (and for a board question who asks) written into `v`: the same keys in a fence, a
    /// list row and a push.
    /// The owner keys as the card fence's contract carries them: the same keys [`Self::add_to`]
    /// writes into a list row and a push.
    fn contract(&self) -> letibot_wire::contract::Owner {
        let mut o = letibot_wire::contract::Owner::session();
        match self {
            CardOwner::Session => {}
            CardOwner::Board {
                seat,
                seat_id,
                board_row,
            } => {
                o.owner = "board".into();
                o.seat = Some(seat.clone());
                o.seat_id = Some(seat_id.clone());
                o.board_row = Some(board_row.clone());
            }
            CardOwner::Elsewhere => o.owner = "elsewhere".into(),
        }
        o
    }

    fn add_to(&self, v: &mut Value) {
        let Some(o) = v.as_object_mut() else {
            return;
        };
        o.insert(
            "owner".into(),
            json!(match self {
                CardOwner::Session => "session",
                CardOwner::Board { .. } => "board",
                CardOwner::Elsewhere => "elsewhere",
            }),
        );
        if let CardOwner::Board {
            seat,
            seat_id,
            board_row,
        } = self
        {
            o.insert("seat".into(), json!(seat));
            o.insert("seat_id".into(), json!(seat_id));
            o.insert("board_row".into(), json!(board_row));
        }
    }

    /// The only card a completion writes into its text - this session's own.
    fn streams_into_chat(&self) -> bool {
        matches!(self, CardOwner::Session)
    }

    /// What `GET /v1/cards` lists and `POST /v1/cards/answer` answers - this session's own
    /// cards and the board questions relayed here. A chat message answers neither.
    fn the_dock_shows(&self) -> bool {
        !matches!(self, CardOwner::Elsewhere)
    }
}

fn kind_word(k: OptionKind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The card an event raised, unless a chat never shows it (a child's card, a peer's).
fn card_from_event(e: &SessionEvent, session: &str, names: &SeatNames) -> Option<PendingCard> {
    let SessionEvent::DecisionRequested {
        req_id,
        kind,
        summary,
        target,
        options,
        choices,
        options_note,
        because,
        subagent,
        advice,
        ..
    } = e
    else {
        return None;
    };
    let owner = owner_of(names, session, req_id, subagent.as_ref());
    if owner == CardOwner::Elsewhere {
        return None;
    }
    Some(PendingCard {
        req_id: req_id.clone(),
        kind: kind.clone(),
        summary: summary.clone(),
        target: target.clone(),
        options: options
            .iter()
            .map(|o: &DecisionOption| CardOption {
                option_id: o.option_id.clone(),
                label: o.label.clone(),
                kind: kind_word(o.kind),
            })
            .collect(),
        choices: choices.clone(),
        options_note: options_note.clone(),
        because: because.clone(),
        owner,
        value: None,
        advice: advice.clone(),
    })
}

/// The same for a card already open when a head attached - the watch's snapshot, the dock's
/// list, the answer's lookup.
fn card_from_open(d: &OpenDecision, session: &str, names: &SeatNames) -> Option<PendingCard> {
    let owner = owner_of(names, session, &d.req_id, d.subagent.as_ref());
    if owner == CardOwner::Elsewhere {
        return None;
    }
    Some(PendingCard {
        req_id: d.req_id.clone(),
        kind: d.kind.clone(),
        summary: d.summary.clone(),
        target: d.target.clone(),
        options: d
            .options
            .iter()
            .map(|o| CardOption {
                option_id: o.option_id.clone(),
                label: o.label.clone(),
                kind: kind_word(o.kind),
            })
            .collect(),
        choices: d.choices.clone(),
        options_note: d.options_note.clone(),
        because: d.because.clone(),
        owner,
        value: None,
        advice: d.advice.clone(),
    })
}

/// A value ask as a dock card. It has no ladder and no value: the value is on the daemon's
/// channel, and what a head is shown is the ask. It is always this session's own - a child's ask
/// waits on the child's hub - so it never goes through `owner_of`, which knows only the `adj-` and
/// `q-` prefixes.
fn value_card(ask: &OpenSecretAsk) -> PendingCard {
    PendingCard {
        req_id: ask.req_id.clone(),
        kind: value_kind(ask).to_string(),
        summary: value_body(ask),
        target: ask.command.trim().to_string(),
        options: Vec::new(),
        choices: Vec::new(),
        options_note: String::new(),
        because: String::new(),
        owner: CardOwner::Session,
        value: Some(ask.clone()),
        advice: None,
    }
}

/// Which value card an ask is: `sudo` when the program asking is sudo itself, `secret` for every
/// other value - an `ssh` passphrase, a `git` password, a named `letibot-secret`. `text`, a plain
/// value shown unmasked, is a kind the dock understands that head-api has no ask for: everything
/// the daemon holds behind a card here is a password or a key.
fn value_kind(ask: &OpenSecretAsk) -> &'static str {
    let first = ask.command.split_whitespace().next().unwrap_or_default();
    if first.rsplit('/').next().unwrap_or(first) == "sudo"
        || ask.prompt.to_ascii_lowercase().contains("sudo")
    {
        "sudo"
    } else {
        "secret"
    }
}

/// The card's heading, in the dock and in the push.
fn value_title(kind: &str) -> String {
    match kind {
        "sudo" => "sudo wants a password".into(),
        _ => "the session wants a secret".into(),
    }
}

/// The card's body: the program's own prompt first - it is the ask in the asker's words - then
/// what the value is for, where it goes, and which command it came from. Never the value: there
/// is no copy of it here to write.
fn value_body(ask: &OpenSecretAsk) -> String {
    let mut lines: Vec<String> = Vec::new();
    let prompt = ask.prompt.trim();
    if !prompt.is_empty() {
        lines.push(prompt.to_string());
    }
    if !ask.for_what.trim().is_empty() {
        lines.push(format!("for: {}", ask.for_what.trim()));
    }
    if !ask.host.trim().is_empty() {
        lines.push(format!("on: {}", ask.host.trim()));
    }
    if !ask.command.trim().is_empty() {
        lines.push(format!("run: {}", ask.command.trim()));
    }
    if ask.waiting > 1 {
        lines.push(format!(
            "{} asks are waiting on this one value",
            ask.waiting
        ));
    }
    lines.join("\n")
}

/// The live `SecretRequested` as the struct a snapshot carries, so one function renders
/// both. The event has no creation stamp; the dock's countdown reads `deadline_ms`.
fn secret_ask(e: &SessionEvent) -> Option<OpenSecretAsk> {
    let SessionEvent::SecretRequested {
        req_id,
        prompt,
        command,
        deadline,
        for_what,
        key,
        keep_ms,
        host,
        waiting,
    } = e
    else {
        return None;
    };
    Some(OpenSecretAsk {
        req_id: req_id.clone(),
        prompt: prompt.clone(),
        command: command.clone(),
        for_what: for_what.clone(),
        key: key.clone(),
        keep_ms: *keep_ms,
        host: host.clone(),
        deadline_ms: *deadline,
        asked_ms: unix_ms_now(),
        waiting: *waiting,
    })
}

/// unix millis, for a card's `created_ms` when the event it came from carries no stamp.
fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// Whose card this is. A board question is known by the daemon's id for it and carries the
/// asker in its `subagent`; a child's card carries a `subagent` under the child's own id.
fn owner_of(
    names: &SeatNames,
    session: &str,
    req_id: &str,
    subagent: Option<&SubagentAsk>,
) -> CardOwner {
    if is_board_ask(req_id) {
        let seat_id = subagent
            .map(|s| s.handle.trim())
            .unwrap_or_default()
            .to_string();
        return CardOwner::Board {
            seat: names.printed(&seat_id),
            seat_id,
            board_row: subagent
                .map(|s| s.task.as_str())
                .unwrap_or_default()
                .to_string(),
        };
    }
    if !subagent.is_some()
        && (req_id.starts_with(&format!("adj-{session}-"))
            || req_id.starts_with(&format!("q-{session}-")))
    {
        CardOwner::Session
    } else {
        CardOwner::Elsewhere
    }
}

/// What the room calls a seat: the one name `room_who` prints a live seat by - its nick, else its
/// title, else its short id, then `@box`. head-api asks it for the seat a board question came from.
pub trait SeatRoster: Send + Sync {
    /// The name the room's `who` answer draws the seat this id is by; `None` when the room does not
    /// answer or holds no such seat.
    fn name_of(&self, seat_id: &str) -> Option<String>;
}

/// The room's own answer, over the bridge's connection to the coordinator: `who` with every seat,
/// since a card may name a seat that has stopped. A reader of a name, so the room mints no
/// seat for it; the connection opens on the first question and stays up.
pub struct RoomRoster {
    socket: PathBuf,
    link: std::sync::OnceLock<crate::rooms::RoomLink>,
}

impl RoomRoster {
    /// This box's coordinator (`LETIBOT_ROOM_SOCKET`, else the data directory's socket).
    pub fn new() -> RoomRoster {
        RoomRoster::at(crate::rooms::socket_path())
    }

    pub fn at(socket: impl Into<PathBuf>) -> RoomRoster {
        RoomRoster {
            socket: socket.into(),
            link: std::sync::OnceLock::new(),
        }
    }
}

impl Default for RoomRoster {
    fn default() -> Self {
        Self::new()
    }
}

impl SeatRoster for RoomRoster {
    fn name_of(&self, seat_id: &str) -> Option<String> {
        let link = self.link.get_or_init(|| {
            let link = crate::rooms::RoomLink::at(&self.socket);
            link.as_reader();
            link
        });
        let reply = link.request(&json!({ "type": "who", "all": true })).ok()?;
        let row = reply["rows"].as_array()?.iter().find(|r| {
            r["seat_id"].as_str() == Some(seat_id) || r["id"].as_str() == Some(seat_id)
        })?;
        row["name"].as_str().map(|name| name.trim().to_string())
    }
}

/// How long one roster answer stands: the dock re-reads every open card on each poll, and the room
/// is asked once per seat a minute, not once per card.
const SEAT_NAME_TTL: Duration = Duration::from_secs(60);

/// What a board card calls the seat that asked: the room's name for the seat's id when a roster is
/// at hand, else the id drawn short at its box. A seat neither names is named by its box.
pub struct SeatNames {
    host: String,
    roster: Option<Arc<dyn SeatRoster>>,
    known: std::sync::Mutex<HashMap<String, (Instant, Option<String>)>>,
}

impl SeatNames {
    /// No roster: every seat is drawn from its id alone.
    pub fn new(host: impl Into<String>) -> SeatNames {
        SeatNames::with_roster(host, None)
    }

    pub fn with_roster(host: impl Into<String>, roster: Option<Arc<dyn SeatRoster>>) -> SeatNames {
        SeatNames {
            host: host.into(),
            roster,
            known: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// The printed handle `name@box` of a seat, the way `room_who` prints a live seat: the room's
    /// answer stands for a minute per seat; without one a seat id becomes its short id at its box,
    /// an existing handle stays as it is, and what resolves to neither is a seat on this box.
    pub fn printed(&self, seat_id: &str) -> String {
        let raw = seat_id.trim();
        if raw.is_empty() {
            return format!("a seat on {}", self.host);
        }
        if let Some(named) = self.named(raw) {
            return named;
        }
        let drawn = letibot_room::chat::drawn(letibot_room::SeatId::parse(raw), None, raw);
        if drawn.contains('@') {
            return drawn;
        }
        format!("a seat on {}", self.host)
    }

    /// The roster's answer for one seat, and the same answer for a minute after: the lock is held
    /// across the room's round trip, so a seat is asked for once however many cards name it.
    fn named(&self, seat_id: &str) -> Option<String> {
        let roster = self.roster.as_ref()?;
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, name)) = known.get(seat_id)
            && at.elapsed() < SEAT_NAME_TTL
        {
            return name.clone();
        }
        let name = roster
            .name_of(seat_id)
            .and_then(|n| Self::handle(&n, seat_id));
        known.insert(seat_id.to_string(), (Instant::now(), name.clone()));
        name
    }

    /// The room's name for a seat as a printed handle: one already at its box stays, a bare nick
    /// takes its box from the id; a name that still is the id says nothing a reader can use.
    fn handle(name: &str, seat_id: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty() || name.contains('/') || name == seat_id {
            return None;
        }
        match (name.contains('@'), letibot_room::SeatId::parse(seat_id)) {
            (true, _) => Some(name.to_string()),
            (false, Some(id)) => Some(letibot_room::chat::handle_of(name, id.host())),
            (false, None) => None,
        }
    }
}

/// The daemon's id for a board question relayed onto a session (`queue_asks::Ask::req_id`,
/// `seat_asks::Ask::req_id`). The TUI's `board_asker` reads the same two prefixes, and so does
/// the session list's own-vs-relayed count (`fleet::asks_of`).
pub(crate) fn is_board_ask(req_id: &str) -> bool {
    req_id.starts_with("relay-ask:") || req_id.starts_with("seat-ask:")
}

fn is_allow_always(o: &CardOption) -> bool {
    is_allow_always_parts(&o.option_id, &o.kind)
}

fn is_allow_always_parts(option_id: &str, kind: &str) -> bool {
    option_id == "allow_always" || kind == "allow_always"
}

/// The rule an `allow_always` rung carries by default: the glob the daemon put in its label's
/// backticks (`Always allow `read` (written to …)`).
fn default_rule(label: &str) -> Option<String> {
    let open = label.find('`')? + 1;
    let close = label[open..].find('`')? + open;
    let rule = label[open..close].trim();
    (!rule.is_empty()).then(|| rule.to_string())
}

/// The markdown block a card becomes in the chat: a permission's numbered ladder, or a question's
/// numbered choices with the head's own `Reply…` row named last. A board question is headed by
/// whose it is, as the TUI heads it. A value card has no ladder: it says what is wanted and where
/// the value goes, and never the value - there is no copy of one here to write.
pub fn describe_card(card: &PendingCard) -> String {
    if let Some(ask) = &card.value {
        // The ask in the program's own words, and the one rule the person typing into it needs.
        // There is no ladder to number and no value here: it goes to that program on one frame.
        let kind = value_kind(ask);
        return format!(
            "**{}**\n{}\n\nType it into the card dock. It goes to that program and nowhere else -\n\
             not to the model, not into the log, not into this chat. Nothing is kept afterwards.\n",
            value_title(kind),
            value_body(ask).trim_end(),
        );
    }
    let mut s = match &card.owner {
        CardOwner::Board { seat, .. } => format!("**Board question from `{seat}`**\n"),
        _ if card.kind == "question" => "**The session asks a question**\n".into(),
        _ => "**The session needs permission**\n".into(),
    };
    if card.kind == "question" {
        s.push_str(card.summary.trim());
        s.push('\n');
        if !card.because.trim().is_empty() {
            s.push_str(&format!("_{}_\n", card.because.trim()));
        }
        if !card.choices.is_empty() {
            for (i, choice) in card.choices.iter().enumerate() {
                s.push_str(&format!("{}. {}\n", i + 1, choice.trim()));
            }
            s.push_str(
                "\nAnswer from the card dock: an option number or its label, or your own words \
                 (Reply…).\n",
            );
        } else {
            s.push_str("\nReply with your answer.\n");
        }
    } else {
        if !card.summary.trim().is_empty() {
            s.push_str(card.summary.trim());
            s.push('\n');
        }
        if !card.target.trim().is_empty() {
            s.push_str(&format!("`{}`\n", card.target.trim()));
        }
        let own = matches!(card.owner, CardOwner::Session);
        for (i, o) in card.options.iter().enumerate() {
            if is_allow_always(o) && !own {
                s.push_str(&format!(
                    "{}. {} _(shown; only answerable from a TUI head)_\n",
                    i + 1,
                    o.label.trim()
                ));
            } else {
                s.push_str(&format!("{}. {}\n", i + 1, o.label.trim()));
            }
        }
        if !card.options_note.trim().is_empty() {
            s.push_str(&format!("_{}_\n", card.options_note.trim()));
        }
        s.push_str("\nAnswer from the card dock: an option number or its label.\n");
    }
    s
}

/// The fences a chat client parses instead of guessing at markdown, and their versions. Defined
/// in `letibot-wire`, which letichat's TypeScript is generated from.
pub use letibot_wire::fence::{
    CARD as CARD_FENCE, CARD_VERSION as CARD_FENCE_VERSION,
    DELIVERY_VERSION as DELIVERY_FENCE_VERSION, FALLBACK_END, FALLBACK_START, FILES as FILES_FENCE,
    FILES_VERSION as FILES_FENCE_VERSION, MEDIA as MEDIA_FENCE,
    MEDIA_VERSION as MEDIA_FENCE_VERSION, NOTICE_VERSION as NOTICE_FENCE_VERSION,
    TOOL as TOOL_FENCE,
};

mod blobs;
mod diffs;
mod media;
mod selection;
pub use selection::{SESSION_SELECTION_TAIL, fence_digest as selection_fence_digest};

/// The JSON contract of one card: the chat client draws buttons from it, and the markdown
/// fallback stays readable where the fence is not understood.
pub fn card_contract(card: &PendingCard) -> serde_json::Value {
    if let Some(ask) = &card.value {
        // The same fence shape, with a masked field to type into instead of a ladder. `masked` is
        // always true here: every ask behind a card is a password or a key.
        let kind = value_kind(ask);
        return Card {
            version: CARD_FENCE_VERSION,
            kind: kind.to_string(),
            masked: true,
            title: value_title(kind),
            body: value_body(ask),
            because: String::new(),
            target: ask.command.trim().to_string(),
            options: Vec::new(),
            options_note: String::new(),
            reply: false,
            free_text: false,
            settled: false,
            note: String::new(),
            deadline_ms: Some(ask.deadline_ms),
            advice: None,
            owner: card.owner.contract(),
        }
        .to_value();
    }
    let question = card.kind == "question";
    let options: Vec<WireOption> = if question {
        card.choices
            .iter()
            .enumerate()
            .map(|(i, choice)| WireOption {
                number: i as u64 + 1,
                label: choice.trim().to_string(),
                option_id: None,
                kind: "choice".into(),
                disabled: false,
                rule: None,
            })
            .collect()
    } else {
        let own = matches!(card.owner, CardOwner::Session);
        card.options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let always = is_allow_always(o);
                WireOption {
                    number: i as u64 + 1,
                    label: o.label.trim().to_string(),
                    option_id: Some(o.option_id.clone()),
                    kind: o.kind.clone(),
                    disabled: always && !own,
                    rule: if always && own {
                        default_rule(&o.label)
                    } else {
                        None
                    },
                }
            })
            .collect()
    };
    Card {
        version: CARD_FENCE_VERSION,
        kind: card.kind.clone(),
        masked: false,
        title: card_title(&card.owner, question),
        body: card.summary.trim().to_string(),
        because: card.because.trim().to_string(),
        target: card.target.trim().to_string(),
        options,
        options_note: card.options_note.trim().to_string(),
        reply: question,
        free_text: question,
        settled: false,
        note: String::new(),
        deadline_ms: None,
        advice: card.advice.as_ref().map(advice_contract),
        owner: card.owner.contract(),
    }
    .to_value()
}

/// A card as one fenced JSON block, followed by the markdown fallback in comment markers.
pub fn card_block(card: &PendingCard) -> String {
    card_fence(&card_contract(card), &describe_card(card))
}

/// The two halves of a card fence: the JSON a client draws from, and the markdown for one that
/// does not. Kept apart so a card that settled long ago can carry its answer in both.
fn card_fence(contract: &Value, fallback: &str) -> String {
    let block = letibot_wire::fence::block(CARD_FENCE, &contract.to_string(), fallback.trim_end());
    format!("{block}\n")
}

/// One card LibreChat was told about, under the label(s) and names it was told under: a resolved
/// notice edits that message back, so it needs the same names.
#[derive(Debug, Clone)]
struct Notified {
    labels: Vec<String>,
    session_id: String,
    model_id: String,
    title: String,
    aliases: Vec<String>,
    /// Whose card it was, so the resolved notice says the same as the card's did.
    owner: CardOwner,
}

/// A completion request's hold on a session's active count, released on every exit path.
struct Active<'a> {
    server: &'a Server,
    session: String,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.server.end_request(&self.session);
    }
}

/// A completion's claim on its session's `progress` row while its own prompt waits in the
/// session's queue - the one wait no event says. Taken off on every exit from the follow, so a
/// status read never answers a wait nobody is in any more.
struct QueuedClaim<'a> {
    server: &'a Server,
    session: &'a str,
    id: String,
}

impl Drop for QueuedClaim<'_> {
    fn drop(&mut self) {
        self.server.release_queued(self.session, &self.id);
    }
}

/// A mode confirmation this server asked the daemon for and nobody has answered. The daemon
/// poses that card in front of a terminal's head only, never the asker's, so the dock's
/// copy is this record; the ask's own watcher takes it down when the daemon settles it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentAsk {
    pub session_id: String,
    /// The daemon's id for the card: the asking head, a colon, the ask's own request id.
    pub req_id: String,
    /// The point asked for, as the daemon spells it.
    pub name: String,
    pub created_ms: u64,
}

/// What the server answers with.
pub struct Server {
    tokens: TokenBook,
    /// The bounds every connection is read under.
    pub limits: ConnLimits,
    pub store: PathBuf,
    pub rundir: PathBuf,
    pub host: String,
    /// What a board card calls the seat that asked: the room's roster when one is at hand.
    pub seat_names: SeatNames,
    /// The pairing table: codes waiting for `/login chat`, and the polls that may claim them.
    pairing: std::sync::Mutex<pair::Pairing>,
    /// The secret the operator-side pairing routes require; `None` refuses them all.
    operator: Option<String>,
    /// Cards are read fresh from the session by `GET /v1/cards`, so nothing is kept here.
    notify: Option<Notifier>,
    /// The last label that drove each session, so a card is announced to that LibreChat account.
    labels: std::sync::Mutex<HashMap<String, String>>,
    /// Every model id a completion named a session by, so a conversation still resolves after a
    /// title change renamed the session's `/v1/models` id.
    aliases: std::sync::Mutex<HashMap<String, Vec<String>>>,
    /// Completion requests in flight per session; a card raised while one is attached is that
    /// request's to deliver, not a notification's.
    active: std::sync::Mutex<HashMap<String, usize>>,
    /// Cards a completion stream already wrote to a client, by (session, req id).
    delivered: std::sync::Mutex<HashSet<(String, String)>>,
    /// Cards raised while a completion request was attached, kept until it drops.
    deferred: std::sync::Mutex<HashMap<(String, String), PendingCard>>,
    /// Cards LibreChat has been told about, by (session, req id).
    notified: std::sync::Mutex<HashMap<(String, String), Notified>>,
    /// Cards that settled, by (session, req id).
    answered: std::sync::Mutex<HashSet<(String, String)>>,
    /// Resolved notices already posted, by (session, req id).
    resolved: std::sync::Mutex<HashSet<(String, String)>>,
    /// The notifier thread's queue; `None` until the background starts (or forever, notifications
    /// off).
    outbox: std::sync::Mutex<Option<mpsc::Sender<Value>>>,
    /// The provider-trouble lines each session has left standing, as the one model the TUI draws
    /// from: what `GET /v1/sessions/{model}/status` answers with. The feed is created when a head
    /// attaches to the session, so an entry means this server has seen its events since then.
    notices: std::sync::Mutex<HashMap<String, letibot_sessionlog::notice::Feed>>,
    /// What each session's running turn is doing, folded from the events this server's heads
    /// see: what `GET /v1/sessions/{model}/status` answers as `progress`. An entry exists once a
    /// watch or a completion attached to the session, or a status read seeded it from a snapshot.
    progress: std::sync::Mutex<HashMap<String, progress::Held>>,
    background: AtomicBool,
    /// Set by [`Server::stop`]: the accept loop and the watch supervisor return at their next turn.
    stopped: AtomicBool,
    /// The watch heads attached, by session id: their stop flag and the generation that owns it.
    watches: std::sync::Mutex<HashMap<String, (u64, Arc<AtomicBool>)>>,
    next_watch: AtomicU64,
    /// Finished watch scans. Sessions exposed at the first one are treated as exposed before.
    watch_scans: AtomicU64,
    /// How long a completion waits for the turn's first token before the stream ends with
    /// an error - a down or stuck model endpoint may not hold the client open for half an hour.
    first_token: Duration,
    /// How long a completion follows a turn before it ends on a `turn_continues` notice.
    turn_patience: Duration,
    /// The box's rooms, for a chat: the operator's connection to the coordinator, and the
    /// live streams it feeds.
    rooms: rooms::Rooms,
    /// The consent ask open on each session, at most one - a newer ask supersedes it. An
    /// `Arc` because the head that waits for the settle outlives the request that posed the ask.
    consents: Arc<std::sync::Mutex<HashMap<String, ConsentAsk>>>,
    /// Room read marks per token label: in memory, or beside the state file when serving.
    read_marks: read_marks::Marks,
    /// Whether `GET /v1/term` is served at all.
    term: bool,
    /// Names sessions were listed under, so a chat's stored `title@box` outlives a rename.
    names: earlier_names::Names,
    /// The projects registry; `None` or a missing file is no named projects.
    pub projects_file: Option<PathBuf>,
    /// The other boxes this head-api merges and proxies; `None` serves this box alone.
    hub: Option<hub::Hub>,
    /// Whether this box runs Claude Code, and so whether `GET /v1/models` carries its rows. The
    /// engine reads `PATH` here in production; a test that counts rows pins its own answer, since
    /// a listing must not depend on what the machine running it happens to have installed.
    claude_available: fn() -> bool,
}

impl Server {
    /// How many times the watch supervisor has looked at the exposed sessions.
    pub fn watch_scans(&self) -> u64 {
        self.watch_scans.load(Ordering::SeqCst)
    }

    /// End [`serve`] on `at`, its listener, and the notifier and watches it started, so every
    /// descriptor the server holds is closed. The connect wakes the blocked accept.
    pub fn stop(&self, at: SocketAddr) {
        self.stopped.store(true, Ordering::SeqCst);
        self.outbox.lock().unwrap_or_else(|e| e.into_inner()).take();
        let _ = TcpStream::connect_timeout(&at, Duration::from_secs(1));
    }

    pub fn new(tokens: Vec<Token>, store: PathBuf, rundir: PathBuf, host: String) -> Server {
        Server {
            limits: ConnLimits::default(),
            seat_names: SeatNames::new(host.clone()),
            tokens: TokenBook::new(tokens, None),
            store,
            rundir,
            host,
            pairing: std::sync::Mutex::new(pair::Pairing::new()),
            operator: None,
            notify: None,
            labels: std::sync::Mutex::new(HashMap::new()),
            aliases: std::sync::Mutex::new(HashMap::new()),
            active: std::sync::Mutex::new(HashMap::new()),
            delivered: std::sync::Mutex::new(HashSet::new()),
            deferred: std::sync::Mutex::new(HashMap::new()),
            notified: std::sync::Mutex::new(HashMap::new()),
            answered: std::sync::Mutex::new(HashSet::new()),
            resolved: std::sync::Mutex::new(HashSet::new()),
            outbox: std::sync::Mutex::new(None),
            notices: std::sync::Mutex::new(HashMap::new()),
            progress: std::sync::Mutex::new(HashMap::new()),
            background: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            watches: std::sync::Mutex::new(HashMap::new()),
            next_watch: AtomicU64::new(1),
            watch_scans: AtomicU64::new(0),
            first_token: FIRST_TOKEN_PATIENCE,
            turn_patience: TURN_PATIENCE,
            rooms: rooms::Rooms::at(crate::rooms::socket_path()),
            consents: Arc::new(std::sync::Mutex::new(HashMap::new())),
            read_marks: read_marks::Marks::in_memory(),
            term: false,
            names: earlier_names::Names::in_memory(),
            projects_file: None,
            hub: None,
            claude_available: letibot_harnessd::claude_engine::available,
        }
    }

    /// The same server, keeping room read marks in `path` so they outlive a restart.
    pub fn with_marks_file(mut self, path: PathBuf) -> Server {
        self.read_marks = read_marks::Marks::at(path);
        self
    }

    /// The same server, keeping the names sessions were listed under in `path`.
    pub fn with_names_file(mut self, path: PathBuf) -> Server {
        self.names = earlier_names::Names::at(path);
        self
    }

    /// The same server as the fleet's hub over `hub`'s boxes.
    pub fn with_hub(mut self, hub: Option<hub::Hub>) -> Server {
        self.hub = hub;
        self
    }

    /// The same server answering Claude Code availability from `probe` rather than reading `PATH`
    /// for itself. Production keeps the engine's probe; a test pins the answer it lists on.
    pub fn with_claude_available(mut self, probe: fn() -> bool) -> Server {
        self.claude_available = probe;
        self
    }

    /// The same server, reading projects from `path` on each request.
    pub fn with_projects_file(mut self, path: Option<PathBuf>) -> Server {
        self.projects_file = path;
        self
    }

    /// The same server under other connection bounds.
    pub fn with_limits(mut self, limits: ConnLimits) -> Server {
        self.limits = limits;
        self
    }

    /// The same server, serving `GET /v1/term` to owner tokens when `on`.
    pub fn with_term(mut self, on: bool) -> Server {
        self.term = on;
        self
    }

    /// The same server with the rooms behind `socket` instead of this box's coordinator.
    pub fn with_room_socket(mut self, socket: PathBuf) -> Server {
        self.rooms = rooms::Rooms::at(socket);
        self
    }

    /// The first-token deadline a completion gets, in place of [`FIRST_TOKEN_PATIENCE`].
    pub fn with_first_token(mut self, patience: Duration) -> Server {
        self.first_token = patience;
        self
    }

    /// The deadline a completion follows a turn for, in place of [`TURN_PATIENCE`].
    pub fn with_turn_patience(mut self, patience: Duration) -> Server {
        self.turn_patience = patience;
        self
    }

    /// The same server, announcing waiting cards to LibreChat at `notify`.
    pub fn with_notify(mut self, notify: Notifier) -> Server {
        self.notify = Some(notify);
        self
    }

    /// The same server, naming a board question's seat as `roster` says the room does; without
    /// one every seat is drawn from its id alone.
    pub fn with_seat_roster(mut self, roster: Arc<dyn SeatRoster>) -> Server {
        self.seat_names = SeatNames::with_roster(self.host.clone(), Some(roster));
        self
    }

    /// The token file this server reloads and that pairing approval writes into.
    pub fn with_token_file(mut self, path: &Path) -> Server {
        self.tokens = TokenBook::new(self.tokens.snapshot(), Some(path.to_path_buf()));
        self
    }

    /// The operator secret the operator-side pairing routes require.
    pub fn with_operator_secret(mut self, secret: &str) -> Server {
        self.operator = Some(secret.to_string());
        self
    }

    /// How long a pairing code waits; tests use a second so expiry needs no five-minute sleep.
    pub fn with_pair_ttl(mut self, ttl: Duration) -> Server {
        self.pairing = std::sync::Mutex::new(pair::Pairing::new().with_ttl(ttl));
        self
    }

    /// The consent ask open on `session`, if this server posed one the daemon has not settled.
    fn consent_on(&self, session: &str) -> Option<ConsentAsk> {
        self.consents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .cloned()
    }

    /// Pose an ask: the dock lists it from here until the daemon settles it. Posed before the
    /// daemon's refusal could arrive, so a settle landing in that window cannot leave the record up.
    fn pose_consent(&self, ask: ConsentAsk) {
        self.consents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ask.session_id.clone(), ask);
    }

    /// The daemon settled `req_id` on `session`, or refused it: the dock's copy comes down.
    fn settle_consent(&self, session: &str, req_id: &str) {
        let mut g = self.consents.lock().unwrap_or_else(|e| e.into_inner());
        if g.get(session).is_some_and(|a| a.req_id == req_id) {
            g.remove(session);
        }
    }

    /// Remember who drove this session and what they called it: the notification names both.
    fn remember_request(&self, session: &str, label: &str, model: &str) {
        self.labels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.to_string(), label.to_string());
        if model.contains('@') {
            self.names.saw([(model, session)], now_ms());
        }
        let mut g = self.aliases.lock().unwrap_or_else(|e| e.into_inner());
        let list = g.entry(session.to_string()).or_default();
        if !model.is_empty() && !list.iter().any(|m| m == model) && list.len() < 12 {
            list.push(model.to_string());
        }
    }

    fn begin_request(&self, session: &str) {
        *self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session.to_string())
            .or_insert(0) += 1;
    }

    /// One completion request is done: at zero, any card it deferred is LibreChat's to hear.
    fn end_request(&self, session: &str) {
        {
            let mut g = self.active.lock().unwrap_or_else(|e| e.into_inner());
            match g.get_mut(session) {
                Some(n) if *n > 1 => {
                    *n -= 1;
                    return;
                }
                Some(_) => {
                    g.remove(session);
                }
                None => return,
            }
        }
        let cards: Vec<PendingCard> = {
            let mut d = self.deferred.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<(String, String)> =
                d.keys().filter(|(s, _)| s == session).cloned().collect();
            keys.into_iter().filter_map(|k| d.remove(&k)).collect()
        };
        self.notify_cards(session, cards);
    }

    /// A completion stream wrote this card to its client: that message is where it lives.
    fn mark_delivered(&self, session: &str, req_id: &str) {
        let key = (session.to_string(), req_id.to_string());
        self.delivered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        self.deferred
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }

    /// Whether no completion has written this card and nobody has answered it.
    fn card_owed(&self, session: &str, req_id: &str) -> bool {
        let key = (session.to_string(), req_id.to_string());
        !self
            .delivered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key)
            && !self
                .answered
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&key)
    }

    /// File what the daemon says about its own provider trouble, so the status route can still
    /// answer with it long after the stream that saw it closed. Every event reaches this - the
    /// watch head's and a completion's - and each one goes through the model the TUI draws from, so
    /// a line stands and comes down on the same events in both heads.
    fn remember_notice(&self, session: &str, event: &SessionEvent, ts: u64) {
        let mut held = self.notices.lock().unwrap_or_else(|e| e.into_inner());
        held.entry(session.to_string())
            .or_default()
            .apply(event, ts);
    }

    /// The lines a snapshot's warnings leave standing, filed when a head attaches: a trouble that
    /// was already on screen before this server started is not lost by the first event after it.
    fn seed_notices(&self, session: &str, warnings: &[letibot_sessionlog::view::Warned]) {
        let mut held = self.notices.lock().unwrap_or_else(|e| e.into_inner());
        held.entry(session.to_string())
            .or_insert_with(|| notices::feed_from_warnings(warnings));
    }

    /// Fold one event into the session's `progress` row. Every event of every head of this
    /// server reaches this - the watch's and each completion's - and the fold keeps the seq of the
    /// last one it took, so the second head to see an event changes nothing.
    fn fold_progress(&self, session: &str, seq: u64, ts: u64, event: &SessionEvent) {
        let mut held = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        let entry = held.entry(session.to_string()).or_default();
        entry.fold.apply(seq, ts, event);
        entry.fed_ms = now_ms();
    }

    /// A head attached and read a snapshot: its reading of the turn is held against what was
    /// held, by how the row is being fed ([`Server::fed`], [`progress::Fold::adopt`]). `spare` is
    /// the completions not to count among the heads on the session - the one that is attaching
    /// counts itself in `active` before it folds anything.
    fn seed_progress(&self, session: &str, fold: &progress::Fold, spare: usize) {
        // The feeding is weighed before the row is locked, so the locks are never nested.
        let fed = self.fed(session, spare);
        let mut held = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        held.entry(session.to_string())
            .or_default()
            .fold
            .adopt(fold, fed);
    }

    /// How the session's `progress` fold is being fed: no head of this server is on the session,
    /// one is and has folded nothing for [`progress::FED_STALE_MS`], or one is folding. A watch
    /// counts as soon as the supervisor enters it, before its attach; a completion from the request
    /// that holds `active`, less `spare`.
    fn fed(&self, session: &str, spare: usize) -> progress::Fed {
        let watched = self
            .watches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(session);
        let completing = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .copied()
            .unwrap_or(0)
            .saturating_sub(spare)
            > 0;
        if !watched && !completing {
            return progress::Fed::Nobody;
        }
        let fed_ms = self
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .map(|held| held.fed_ms)
            .unwrap_or(0);
        if now_ms().saturating_sub(fed_ms) > progress::FED_STALE_MS {
            progress::Fed::Late
        } else {
            progress::Fed::Live
        }
    }

    /// A completion of this server's saw its own prompt in the session's queue: while it waits
    /// there, the status read answers its wait rather than the running turn's phase.
    fn hold_queued(&self, session: &str, queued: progress::Queued) {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session.to_string())
            .or_default()
            .queued = Some(queued);
    }

    /// Whether the fold holds a turn in flight for `session`: what counts as the one ahead of a
    /// prompt that has just joined the queue.
    fn a_turn_is_in_flight(&self, session: &str) -> bool {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .is_some_and(|held| held.fold.turn_id().is_some())
    }

    /// That completion is done waiting - its turn opened, or its stream ended: the claim comes
    /// off, and only its own, since a later prompt may have claimed the row since.
    fn release_queued(&self, session: &str, id: &str) {
        let mut held = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = held.get_mut(session)
            && entry.queued.as_ref().is_some_and(|q| q.id == id)
        {
            entry.queued = None;
        }
    }

    /// The `progress` of one session as a status read answers it. `snapshot` is the read's own,
    /// from the head it attached as, and `live` whether a daemon holds the session: nothing is
    /// answered for a session no daemon answers for, whatever an old fold remembers. The held
    /// fold is read against the snapshot by how it is being fed ([`Server::fed`]): with no head of
    /// this server on the session the snapshot is the whole reading, and a turn the daemon has
    /// left is not answered. A queued completion's claim outranks both.
    fn progress_json(&self, session: &str, snapshot: Option<&Snapshot>, live: bool) -> Value {
        if !live {
            return Value::Null;
        }
        let fed = self.fed(session, 0);
        let mut held = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        let entry = held.entry(session.to_string()).or_default();
        if let Some(s) = snapshot {
            entry.fold.seed(s, fed);
        }
        entry.current().map(|p| p.to_json()).unwrap_or(Value::Null)
    }

    /// The labels a session's cards go to: the account that last drove it when that is an owner
    /// line, else every owner line plus that account while its line still reaches the session. A
    /// card carries the command it asks about, so it never goes to an account that may not see it.
    fn labels_for(&self, session: &str) -> Vec<String> {
        let driver = self
            .labels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .cloned();
        let tokens = self.tokens.snapshot();
        let is_owner = |label: &str| tokens.iter().any(|t| t.owner && t.label == label);
        if let Some(label) = &driver
            && is_owner(label)
        {
            return vec![label.clone()];
        }
        let mut out: Vec<String> = Vec::new();
        for t in &tokens {
            if t.owner && !out.contains(&t.label) {
                out.push(t.label.clone());
            }
        }
        let names: Vec<String> = self
            .aliases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .cloned()
            .unwrap_or_default();
        let mut ids: Vec<&str> = names.iter().map(String::as_str).collect();
        ids.push(session);
        if let Some(label) = driver
            && !out.contains(&label)
            && self.reaches(&label, false, &ids)
        {
            out.push(label);
        }
        out
    }

    fn queue(&self, body: Value) {
        let g = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(body);
        }
    }

    /// The watch saw a card this session is waiting on.
    fn watch_card(&self, session: &str, card: PendingCard) {
        self.notify_cards(session, vec![card]);
    }

    /// Whether a card was never announced, delivered by a stream, or answered.
    fn is_fresh(&self, key: &(String, String)) -> bool {
        !self
            .delivered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
            && !self
                .answered
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(key)
            && !self
                .notified
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(key)
    }

    /// Who a session's cards are announced to and under which names, while it is exposed.
    fn notified_info(&self, session: &str, owner: &CardOwner) -> Option<Notified> {
        let row = exposed(&self.store, &self.rundir, &self.host)
            .ok()?
            .into_iter()
            .find(|r| r.session_id == session)?;
        let title = row
            .model_id
            .rsplit_once('@')
            .map(|(name, _)| name.to_string())
            .unwrap_or_else(|| row.model_id.clone());
        let mut aliases = vec![row.model_id.clone(), row.session_id.clone()];
        if let Some(seen) = self
            .aliases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
        {
            aliases.extend(seen.iter().cloned());
        }
        let mut unique: Vec<String> = Vec::new();
        for a in aliases {
            if !a.is_empty() && !unique.contains(&a) {
                unique.push(a);
            }
        }
        Some(Notified {
            labels: self.labels_for(session),
            session_id: row.session_id,
            model_id: row.model_id,
            title,
            aliases: unique,
            owner: owner.clone(),
        })
    }

    /// Cards already open when the watch attached to a session that stayed exposed (head-api or
    /// the daemon restarted): recorded as announced so their answers still settle the dock, never
    /// pushed, because the person was told about them before.
    fn seed_seen(&self, session: &str, cards: Vec<PendingCard>) {
        for card in cards {
            let key = (session.to_string(), card.req_id.clone());
            if !self.is_fresh(&key) {
                continue;
            }
            self.deferred
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            let Some(info) = self.notified_info(session, &card.owner) else {
                return;
            };
            self.notified
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(key)
                .or_insert(info);
        }
    }

    /// Announce cards to LibreChat as ONE push: the newest card, with `open_cards` counting the
    /// batch when it holds more than one. A backlog is one notification, never one per card.
    fn notify_cards(&self, session: &str, cards: Vec<PendingCard>) {
        let busy = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .copied()
            .unwrap_or(0)
            > 0;
        let mut fresh: Vec<PendingCard> = Vec::new();
        for card in cards {
            let key = (session.to_string(), card.req_id.clone());
            if !self.is_fresh(&key) || fresh.iter().any(|c| c.req_id == card.req_id) {
                continue;
            }
            // A running completion may write the card into its own text. A value card never is,
            // so deferring it would wait for the turn the missing value is holding up.
            if busy && card.value.is_none() {
                self.deferred
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, card);
                continue;
            }
            fresh.push(card);
        }
        let Some(card) = fresh.last().cloned() else {
            return;
        };
        let Some(info) = self.notified_info(session, &card.owner) else {
            return;
        };
        let mut count = 0;
        {
            let mut n = self.notified.lock().unwrap_or_else(|e| e.into_inner());
            for c in &fresh {
                let key = (session.to_string(), c.req_id.clone());
                if n.contains_key(&key) {
                    continue;
                }
                let mut one = info.clone();
                one.owner = c.owner.clone();
                n.insert(key, one);
                count += 1;
            }
        }
        if count == 0 {
            return;
        }
        let card = &card;
        let markdown = card_block(card);
        for label in &info.labels {
            let mut body = json!({
                "type": "card",
                "label": label,
                "session_id": info.session_id,
                "model_id": info.model_id,
                "title": info.title,
                "decision_id": card.req_id,
                "req_id": card.req_id,
                "markdown": markdown,
                "aliases": info.aliases,
            });
            if count > 1 {
                body["open_cards"] = json!(count);
            }
            card.owner.add_to(&mut body);
            self.queue(body);
        }
    }

    /// The watch saw a card settle: tell LibreChat unless that very account answered it there.
    fn watch_answered(&self, session: &str, req_id: &str, by: &Decider) {
        let key = (session.to_string(), req_id.to_string());
        self.answered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        self.deferred
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        let info = self
            .notified
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        let Some(info) = info else {
            return;
        };
        let via_chat = format!("{IDENTITY_PREFIX}:");
        if let Some(label) = by.identity.strip_prefix(&via_chat)
            && info.labels.iter().any(|l| l == label)
        {
            return;
        }
        if !self
            .resolved
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key)
        {
            return;
        }
        // A person's answer from another head is a terminal head to a LibreChat reader; a timeout
        // or a cancel closed the card with nobody's answer, and must not claim one.
        let note = if by.kind == "human" {
            "answered in a terminal head"
        } else {
            "this card is no longer open"
        };
        for label in &info.labels {
            let mut body = json!({
                "type": "resolved",
                "label": label,
                "session_id": info.session_id,
                "model_id": info.model_id,
                "title": info.title,
                "decision_id": req_id,
                "req_id": req_id,
                "note": note,
                "aliases": info.aliases,
            });
            info.owner.add_to(&mut body);
            self.queue(body);
        }
    }

    /// The label of the token `given` equals, in constant time per entry, as the file reads now.
    pub fn authorize(&self, given: &str) -> Option<String> {
        self.tokens.authorize(given).map(|(label, _)| label)
    }

    /// The label and whether the line carries the `owner` marker.
    pub fn authorize_with_owner(&self, given: &str) -> Option<(String, bool)> {
        self.tokens.authorize(given)
    }

    /// Whether `label` may reach a session known by `ids` (its session id, model name): an owner
    /// line reaches every exposed session, any other line only one its `sessions=` names, or `*`.
    pub fn reaches(&self, label: &str, owner: bool, ids: &[&str]) -> bool {
        owner
            || self.tokens.snapshot().iter().any(|t| {
                t.label == label
                    && t.shares
                        .iter()
                        .any(|s| s == "*" || ids.iter().any(|id| !id.is_empty() && id == s))
            })
    }

    fn reaches_row(&self, label: &str, owner: bool, row: &Exposed) -> bool {
        self.reaches(label, owner, &[&row.session_id, &row.model_id])
    }

    /// Whether the token `given` carries `scope` (see [`SCOPE_MEDIA_READ`]).
    pub fn allows(&self, given: &str, scope: &str) -> bool {
        self.tokens.allows(given, scope)
    }
}

/// One exposed session as `/v1/models` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    pub session_id: String,
    pub model_id: String,
    pub title: String,
    pub workspace: String,
    pub socket: PathBuf,
    pub created_ms: i64,
    /// The protocol the daemon holding it speaks. Below this build's, the daemon still runs a
    /// replaced binary and re-executes itself when idle.
    pub daemon_protocol: u32,
}

impl Exposed {
    /// The daemon's protocol when it is older than this build's, for the `stale` keys.
    pub fn stale(&self) -> Option<u32> {
        stale_protocol(self.daemon_protocol)
    }
}

/// `Some(proto)` for a daemon protocol below this build's; zero is "not asked" and never stale.
fn stale_protocol(proto: u32) -> Option<u32> {
    (proto > 0 && proto < letibot_sessionlog::PROTOCOL_VERSION).then_some(proto)
}

/// The additive keys a stale daemon's row carries: `stale` and the daemon's protocol, and what
/// happens next. Absent for a current daemon, so its body is the one it always was.
fn put_stale(body: &mut Value, proto: Option<u32>) {
    if let Some(proto) = proto {
        body["stale"] = Value::Bool(true);
        body["daemon_protocol"] = Value::from(proto);
        body["stale_note"] = Value::from(stale_said(proto));
    }
}

fn stale_said(proto: u32) -> String {
    format!(
        "session's daemon runs an older build (protocol {proto}, this server {}); it restarts \
         when idle",
        letibot_sessionlog::PROTOCOL_VERSION
    )
}

/// The sessions of this box's daemons with `/remote-control` on and a daemon answering on the
/// socket their workspace hashes to.
pub fn exposed(store_path: &Path, rundir: &Path, host: &str) -> Result<Vec<Exposed>, String> {
    exposed_at(store_path, rundir, host, false)
}

/// [`exposed`] with each daemon read through [`crate::fleet::briefs_cached`]: `GET /v1/models` is a
/// page load, and a burst of them asks every daemon on the box the same question. A chat resolving
/// a model reads [`exposed`], because it acts on the answer.
pub fn exposed_cached(
    store_path: &Path,
    rundir: &Path,
    host: &str,
) -> Result<Vec<Exposed>, String> {
    exposed_at(store_path, rundir, host, true)
}

fn exposed_at(
    store_path: &Path,
    rundir: &Path,
    host: &str,
    cached: bool,
) -> Result<Vec<Exposed>, String> {
    if !crate::store::exists(store_path) {
        return Ok(Vec::new());
    }
    let store = crate::store::open_read(store_path, "session", None)?;
    let rows = store
        .remote_control_sessions()
        .map_err(|e| format!("{}: {e}", store_path.display()))?;
    let mut by_ws: std::collections::BTreeMap<String, Vec<_>> = std::collections::BTreeMap::new();
    for s in rows {
        by_ws.entry(s.workspace_root.clone()).or_default().push(s);
    }
    let mut out = Vec::new();
    for (workspace, members) in by_ws {
        let socket = crate::daemon::socket_in(rundir, &crate::daemon::key(Path::new(&workspace)));
        if !crate::daemon::is_up(&socket) {
            continue;
        }
        // One read answers for every row of the folder; a row the daemon does not hold is
        // on disk only and must not be exposed as a model that would 502 on chat.
        let (live, proto): (HashSet<String>, u32) = match if cached {
            crate::fleet::briefs_cached(&socket, "", crate::fleet::ATTACH_TIMEOUT)
        } else {
            crate::fleet::briefs_and_protocol(&socket, "", crate::fleet::ATTACH_TIMEOUT)
        } {
            Ok((all, proto)) => (
                all.into_iter()
                    .filter(|b| b.live)
                    .map(|b| b.session_id)
                    .collect(),
                proto,
            ),
            Err(_) => continue,
        };
        for s in members {
            if !live.contains(&s.id) {
                continue;
            }
            let title = s.title.clone().unwrap_or_default();
            let name = if title.trim().is_empty() {
                letibot_sessionlog::registry::short_id(&s.id)
            } else {
                title.trim().to_string()
            };
            out.push(Exposed {
                model_id: format!("{name}@{host}"),
                session_id: s.id.clone(),
                title,
                workspace: s.workspace_root.clone(),
                socket: socket.clone(),
                created_ms: s.created_ms,
                daemon_protocol: proto,
            });
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.created_ms));
    Ok(out)
}

/// One row of `/v1/models`, and whether a daemon is standing behind it.
#[derive(Debug, Clone)]
pub struct ModelRow {
    pub session_id: String,
    pub model_id: String,
    pub created_ms: i64,
    pub running: bool,
    /// The daemon's protocol when it is older than this build's.
    pub stale: Option<u32>,
    /// The folder the session works in, and the box its tools run on: what places it in a project.
    pub workspace: String,
    pub host: String,
}

/// Everything `/v1/models` lists: the live exposed sessions, and the ones the store holds with
/// `/remote-control` on whose daemon is down. The stopped rows are what lets a chat survive a
/// reboot - LibreChat validates the model id it stored against this list and refuses the whole
/// conversation when it is not there, so a session that is merely asleep has to stay listed and
/// say so. Archived sessions are not: `remote_control_sessions` leaves them out.
pub fn model_rows(store_path: &Path, rundir: &Path, host: &str) -> Result<Vec<ModelRow>, String> {
    let mut out: Vec<ModelRow> = exposed_cached(store_path, rundir, host)?
        .into_iter()
        .map(|r| {
            let placed = crate::fleet::placed_host(&r.socket);
            ModelRow {
                stale: r.stale(),
                session_id: r.session_id,
                model_id: r.model_id,
                created_ms: r.created_ms,
                running: true,
                workspace: r.workspace,
                host: placed,
            }
        })
        .collect();
    let live: HashSet<String> = out.iter().map(|r| r.session_id.clone()).collect();
    if crate::store::exists(store_path) {
        let store = crate::store::open_read(store_path, "session", None)
            .map_err(|e| format!("{}: {e}", store_path.display()))?;
        let rows = store
            .remote_control_sessions()
            .map_err(|e| format!("{}: {e}", store_path.display()))?;
        out.extend(rows.into_iter().filter(|s| !live.contains(&s.id)).map(|s| {
            let title = s.title.clone().unwrap_or_default();
            let name = if title.trim().is_empty() {
                letibot_sessionlog::registry::short_id(&s.id)
            } else {
                title.trim().to_string()
            };
            let socket =
                crate::daemon::socket_in(rundir, &crate::daemon::key(Path::new(&s.workspace_root)));
            let placed = crate::fleet::placed_host(&socket);
            ModelRow {
                model_id: format!("{name}@{host}"),
                session_id: s.id,
                created_ms: s.created_ms,
                running: false,
                stale: None,
                workspace: s.workspace_root,
                host: placed,
            }
        }));
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.created_ms));
    Ok(out)
}

/// A model id names an exposed session by its current display id, its id, or the short id an
/// untitled conversation was listed under before its first turn gave it a title: a chat a client
/// started under `…abcd@box` keeps resolving after the session is auto-titled.
fn names(model: &str, row: &Exposed, host: &str) -> bool {
    if model == row.model_id || model == row.session_id {
        return true;
    }
    let (name, boxname) = match model.rsplit_once('@') {
        Some((n, b)) => (n, Some(b)),
        None => (model, None),
    };
    if let Some(b) = boxname
        && b != host
    {
        return false;
    }
    let short = letibot_sessionlog::registry::short_id(&row.session_id);
    let title = row.title.trim();
    name == row.session_id || name == short || (!title.is_empty() && name == title)
}

fn resolve_exposed(server: &Server, model: &str) -> Result<Option<Exposed>, String> {
    // A client may percent-encode the `@` of `name@box` in the path; every route resolves the
    // decoded word, so no route depends on its caller having decoded it first.
    let model = decode_segment(model);
    let rows = exposed(&server.store, &server.rundir, &server.host)?;
    server.names.saw(
        rows.iter()
            .map(|r| (r.model_id.as_str(), r.session_id.as_str())),
        now_ms(),
    );
    if let Some(i) = rows.iter().position(|r| names(&model, r, &server.host)) {
        return Ok(rows.into_iter().nth(i));
    }
    let Some(session) = earlier_holder(server, &model) else {
        return Ok(None);
    };
    Ok(rows.into_iter().find(|r| r.session_id == session))
}

/// The session a name no session holds now last belonged to: a chat's stored `title@box` after
/// a rename. A bare title is read as this box's.
fn earlier_holder(server: &Server, model: &str) -> Option<String> {
    let full = if model.contains('@') {
        model.to_string()
    } else {
        format!("{model}@{}", server.host)
    };
    server.names.session_of(&full)
}

// ---------------------------------------------------------------------------
// the OpenAI wire
// ---------------------------------------------------------------------------

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The same clock in millis, for the `created_ms` a card carries.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn random_hex(bytes: usize) -> String {
    use std::io::Read;
    let mut raw = vec![0u8; bytes];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut raw))
        .is_ok();
    if !ok {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        return format!("{n:016x}");
    }
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

fn openai_error(stream: &mut TcpStream, status: u16, why: &str) {
    let body = json!({
        "error": {
            "message": why,
            "type": "invalid_request_error",
        }
    });
    reply::json(stream, status, None, &body);
}

/// An OpenAI error with a machine `code`, for a client that branches on it.
fn openai_error_code(stream: &mut TcpStream, status: u16, code: &str, why: &str) {
    let mut body = json!({
        "error": {
            "message": why,
            "type": "invalid_request_error",
            "code": code,
        }
    });
    known_issues::annotate(&mut body["error"]);
    reply::json(stream, status, None, &body);
}

/// The `401` writer: the body `openai_error` builds, byte for byte, plus one header line the
/// caller owes. Step 1 of the auth migration is explicit that a `401` keeps its body and gains
/// only headers (`docs/protocol/auth.md`), so this is the one place the addition happens.
fn openai_error_header(stream: &mut TcpStream, status: u16, extra: &str, why: &str) {
    let body = json!({
        "error": {
            "message": why,
            "type": "invalid_request_error",
        }
    });
    reply::json_with(stream, status, None, extra, &body);
}

/// A turn that failed or timed out, as an OpenAI-style error. The same body an opened
/// stream carries as its error chunk; headers+502 is what a caller that has not streamed yet gets.
fn turn_error(why: &str) -> Value {
    json!({
        "error": {
            "message": why,
            "type": "server_error",
            "code": "turn_failed",
        }
    })
}

/// The text of one OpenAI message content field: a string, or the text parts of an array.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .map(|p| p.get("text").and_then(Value::as_str).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Only the last user message: LibreChat resends the history every request, and the session keeps
/// its own conversation, so the history is ignored.
pub fn last_user_message(body: &Value) -> Option<String> {
    let messages = body.get("messages")?.as_array()?;
    let last = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))?;
    let text = content_text(last.get("content").unwrap_or(&Value::Null));
    (!text.trim().is_empty()).then(|| text.trim().to_string())
}

struct Emitter<'a> {
    stream: &'a mut TcpStream,
    streaming: bool,
    opened: bool,
    id: String,
    created: u64,
    model: String,
    content: String,
    reasoning: String,
    gone: bool,
    /// The client named `letibot-media` in `letibot.fences`. A chat that never asked reads the
    /// fallback lines alone, so a fence it cannot parse is never drawn as raw JSON.
    reads_media: bool,
}

impl<'a> Emitter<'a> {
    fn new(stream: &'a mut TcpStream, streaming: bool, model: &str) -> Emitter<'a> {
        Emitter {
            stream,
            streaming,
            opened: false,
            id: format!("chatcmpl-{}", random_hex(12)),
            created: now_secs(),
            model: model.to_string(),
            content: String::new(),
            reasoning: String::new(),
            gone: false,
            reads_media: false,
        }
    }

    fn open(&mut self) -> bool {
        if self.opened {
            return !self.gone;
        }
        self.opened = true;
        if !self.streaming {
            return true;
        }
        let ok = reply::sse_head(self.stream).is_ok();
        if !ok {
            self.gone = true;
        }
        ok
    }

    fn chunk(&mut self, delta: Value, finish_reason: Option<&str>) -> bool {
        if !self.streaming || self.gone {
            return !self.gone;
        }
        if !self.open() {
            return false;
        }
        let chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        let ok = write!(self.stream, "data: {chunk}\n\n")
            .and_then(|_| self.stream.flush())
            .is_ok();
        if !ok {
            self.gone = true;
        }
        ok
    }

    fn content(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return !self.gone;
        }
        self.content.push_str(text);
        self.chunk(json!({ "content": text }), None)
    }

    fn reasoning(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return !self.gone;
        }
        self.reasoning.push_str(text);
        self.chunk(json!({ "reasoning_content": text }), None)
    }

    /// One conversation row as its own SSE event, in the shape `GET …/history` spells it. A new
    /// event kind beside the chunks: a client that knows no `row` ignores it, so nothing moves.
    fn row(&mut self, row: &Value) -> bool {
        if !self.streaming || self.gone {
            return !self.gone;
        }
        if !self.open() {
            return false;
        }
        let ok = write!(self.stream, "event: row\ndata: {row}\n\n")
            .and_then(|_| self.stream.flush())
            .is_ok();
        if !ok {
            self.gone = true;
        }
        ok
    }

    /// The one line an interrupted turn ends on, alone in its paragraph: the last content delta.
    fn stopped(&mut self) -> bool {
        let prefix = match self.content.as_str() {
            s if s.is_empty() || s.ends_with("\n\n") => "",
            s if s.ends_with('\n') => "\n",
            _ => "\n\n",
        };
        self.content(&format!("{prefix}_Stopped._"))
    }

    fn heartbeat(&mut self) -> bool {
        if !self.streaming || !self.opened || self.gone {
            return !self.gone;
        }
        let ok = write!(self.stream, ": keepalive\n\n")
            .and_then(|_| self.stream.flush())
            .is_ok();
        if !ok {
            self.gone = true;
        }
        ok
    }

    /// The turn failed or did not answer in time. An OpenAI-style error either way: an error
    /// chunk and `[DONE]` on a stream that has already opened, and a JSON error body for the
    /// caller to send as a 502 when it has not.
    fn failed(&mut self, why: &str) -> Option<Value> {
        let body = turn_error(why);
        if self.streaming {
            if self.opened {
                if !self.gone {
                    let _ = write!(self.stream, "data: {body}\n\ndata: [DONE]\n\n");
                    let _ = self.stream.flush();
                }
                return None;
            }
            return Some(body);
        }
        Some(body)
    }

    /// Finish the stream (SSE tail + `[DONE]`) or answer the JSON body, and give the body back
    /// for the non-streaming caller to write.
    fn conclude(&mut self, finish_reason: &str) -> Option<Value> {
        if self.streaming {
            if !self.gone {
                let _ = self.open();
            }
            if !self.gone && self.opened {
                let _ = self.chunk(json!({}), Some(finish_reason));
                let _ = write!(self.stream, "data: [DONE]\n\n");
                let _ = self.stream.flush();
            }
            None
        } else {
            let mut message = json!({ "role": "assistant", "content": self.content });
            if !self.reasoning.is_empty() {
                message["reasoning_content"] = json!(self.reasoning);
            }
            Some(json!({
                "id": self.id,
                "object": "chat.completion",
                "created": self.created,
                "model": self.model,
                "choices": [{
                    "index": 0,
                    "message": message,
                    "finish_reason": finish_reason,
                }],
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// the server
// ---------------------------------------------------------------------------

/// Accept forever, one thread per connection: an OpenAI-compatible HTTP server whose every
/// completion is a head of a session.
pub fn serve(listener: TcpListener, server: Arc<Server>) {
    start_background(&server);
    let open = Arc::new(AtomicUsize::new(0));
    let unauthenticated = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming().flatten() {
        if server.stopped.load(Ordering::SeqCst) {
            return;
        }
        // A connection over either bound is closed unread: a thread each is the cost of one.
        let Some(conn) = Slot::take(&open, server.limits.connections) else {
            continue;
        };
        let Some(pre) = Slot::take(&unauthenticated, server.limits.pre_auth) else {
            continue;
        };
        let server = server.clone();
        let _ = std::thread::Builder::new()
            .name("head-api-conn".into())
            .spawn(move || {
                let _conn = conn;
                let mut pre = Some(pre);
                let mut stream = stream;
                handle(&mut stream, &server, &mut pre);
            });
    }
}

/// The most body a request takes before its bearer is checked.
pub const PRE_AUTH_BODY: usize = 64 * 1024;

/// The bounds a connection is served under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnLimits {
    /// Most connections open at once, streams included.
    pub connections: usize,
    /// Most connections open at once that have not shown a valid bearer yet.
    pub pre_auth: usize,
    /// How long one read may wait while the request is being read.
    pub read: Duration,
    /// How long one write may wait on a client that does not read.
    pub write: Duration,
}

impl Default for ConnLimits {
    fn default() -> ConnLimits {
        ConnLimits {
            connections: 512,
            pre_auth: 64,
            read: Duration::from_secs(15),
            write: Duration::from_secs(60),
        }
    }
}

/// One place under a bound, given back when dropped.
pub struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(count: &Arc<AtomicUsize>, max: usize) -> Option<Slot> {
        count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(count.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One notifier thread and one watch supervisor per server, started on the first `serve`. With no
/// notify endpoint neither runs: no watch head is attached and no POST is ever sent.
fn start_background(server: &Arc<Server>) {
    if server.background.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(notifier) = server.notify.clone() else {
        return;
    };
    let (tx, rx) = mpsc::channel::<Value>();
    *server.outbox.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    let _ = std::thread::Builder::new()
        .name("head-api-notify".into())
        .spawn(move || notify_loop(notifier, rx));
    let s = server.clone();
    let _ = std::thread::Builder::new()
        .name("head-api-watch".into())
        .spawn(move || watch_supervisor(s));
}

/// Post each notice on its own thread, in order: the watch and the HTTP routes never wait on it.
fn notify_loop(notifier: Notifier, rx: Receiver<Value>) {
    for body in rx {
        if let Err(why) = notifier.post(&body) {
            eprintln!("{}", notify_failure_line(&body, &why));
        }
    }
}

/// The journal line for a notification LibreChat refused. It names the token label, because an
/// unmapped label is fixed by mapping that label and nothing else says which one it was.
fn notify_failure_line(body: &Value, why: &str) -> String {
    let kind = body.get("type").and_then(Value::as_str).unwrap_or("notice");
    let id = body
        .get("decision_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let label = body
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("letibot-mcp head-api: notify {kind} {id} for label `{label}` failed: {why}")
}

/// Keeps one watch head on every exposed session, and takes it off when exposure ends.
fn watch_supervisor(server: Arc<Server>) {
    // Sessions exposed at the previous scan. `None` before the first: what is exposed when
    // head-api starts was exposed before it, and its open cards were announced then.
    let mut before: Option<HashSet<String>> = None;
    loop {
        if server.stopped.load(Ordering::SeqCst) {
            for (_, (_, stop)) in server
                .watches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
            {
                stop.store(true, Ordering::SeqCst);
            }
            return;
        }
        let rows = exposed(&server.store, &server.rundir, &server.host).unwrap_or_default();
        let live: HashSet<String> = rows.iter().map(|r| r.session_id.clone()).collect();
        {
            let mut w = server.watches.lock().unwrap_or_else(|e| e.into_inner());
            w.retain(|id, (_, stop)| {
                if live.contains(id) {
                    true
                } else {
                    stop.store(true, Ordering::SeqCst);
                    false
                }
            });
        }
        for row in rows {
            let need = !server
                .watches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&row.session_id);
            if !need {
                continue;
            }
            let generation = server.next_watch.fetch_add(1, Ordering::SeqCst);
            let stop = Arc::new(AtomicBool::new(false));
            server
                .watches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(row.session_id.clone(), (generation, stop.clone()));
            let s = server.clone();
            let session = row.session_id.clone();
            let socket = row.socket.clone();
            let announce = before.as_ref().is_some_and(|b| !b.contains(&session));
            let _ = std::thread::Builder::new()
                .name("head-api-watch-one".into())
                .spawn(move || {
                    watch_session(&s, &socket, &session, &stop, announce);
                    let mut w = s.watches.lock().unwrap_or_else(|e| e.into_inner());
                    if w.get(&session).is_some_and(|(g, _)| *g == generation) {
                        w.remove(&session);
                    }
                });
        }
        before = Some(live);
        server.watch_scans.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(WATCH_SCAN);
    }
}

/// One exposed session's watch: acks every event and turns cards and their answers into notices.
/// A deciding head that never answers - without one, a permission or question raised with no
/// completion request attached is refused rather than posed, and LibreChat would never see it.
/// `announce`: the session was just exposed, so the cards already open are one push; otherwise
/// they were announced before this watch and are only recorded.
fn watch_session(
    server: &Arc<Server>,
    socket: &Path,
    session: &str,
    stop: &Arc<AtomicBool>,
    announce: bool,
) {
    let caps = Caps {
        can_decide: true,
        row_bodies: true,
        ..Caps::default()
    };
    let Ok((mut client, hello, reader)) =
        HeadClient::attach(socket, session, 0, HEAD_KIND, WATCH_IDENTITY, caps)
    else {
        return;
    };
    let (open, asks, warnings, progress) = match &hello {
        ServerFrame::Hello {
            snapshot: Some(s), ..
        } => (
            s.open_decisions.clone(),
            s.open_secrets.clone(),
            s.warnings.clone(),
            progress::Fold::from_snapshot(s),
        ),
        _ => (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            progress::Fold::default(),
        ),
    };
    server.seed_notices(session, &warnings);
    server.seed_progress(session, &progress, 0);
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("head-api-watch-pump".into())
        .spawn(move || pump(reader, tx));
    if spawned.is_err() {
        let _ = client.detach();
        return;
    }
    // A value ask raised before this watch attached: the event that raised it is stripped from
    // every replay, so the snapshot is the only place it can still be found.
    let backlog: Vec<PendingCard> = open
        .iter()
        .filter_map(|d| card_from_open(d, session, &server.seat_names))
        .chain(asks.iter().map(value_card))
        .collect();
    if announce {
        server.notify_cards(session, backlog);
    } else {
        server.seed_seen(session, backlog);
    }
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match rx.recv_timeout(WATCH_TICK) {
            Ok(Inbound::Frame(ServerFrame::Event(Envelope { seq, event, ts, .. }))) => {
                let _ = client.ack(Ack {
                    seq,
                    rendered: 1,
                    filtered: 0,
                });
                // The watch is the only head attached to a session with no completion running, so
                // it is what keeps a trouble standing for `GET /v1/sessions/{model}/status` - and
                // what folds the turn's phase while no chat is following it.
                server.remember_notice(session, &event, ts);
                server.fold_progress(session, seq, ts, &event);
                match &event {
                    SessionEvent::DecisionRequested { .. } => {
                        if let Some(card) = card_from_event(&event, session, &server.seat_names) {
                            server.watch_card(session, card);
                        }
                    }
                    SessionEvent::DecisionAnswered { req_id, by, .. } => {
                        server.watch_answered(session, req_id, by);
                    }
                    SessionEvent::SecretRequested { .. } => {
                        if let Some(ask) = secret_ask(&event) {
                            server.watch_card(session, value_card(&ask));
                        }
                    }
                    SessionEvent::SecretSettled { req_id, given, by } => {
                        // The event names who settled it and whether a value went. A refusal and a
                        // helper that had given up are both `given: false`, and neither is an
                        // answer to claim, so only a value is reported as one.
                        server.watch_answered(
                            session,
                            req_id,
                            &Decider {
                                kind: if *given {
                                    "human".into()
                                } else {
                                    String::new()
                                },
                                identity: by.clone(),
                            },
                        );
                    }
                    _ => {}
                }
            }
            Ok(Inbound::Frame(ServerFrame::Selection {
                rev,
                by,
                stale: false,
                client_request_id: Some(_),
                ..
            })) => server.watch_selection(session, rev, &by),
            Ok(Inbound::Frame(ServerFrame::ModeSettled { req_id, .. })) => {
                // A mode confirmation has settled - a person's yes or no at a terminal, or a
                // newer ask's supersede - and the dock's copy comes down with it. The settle goes to
                // every head of the session, so a watch sees it although the card was never posed in
                // front of it: `remote` is not a person's head.
                server.settle_consent(session, &req_id);
            }
            Ok(Inbound::Frame(ServerFrame::Bye { .. })) => break,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = client.detach();
}

fn handle(stream: &mut TcpStream, server: &Server, pre_auth: &mut Option<Slot>) {
    // Every non-2xx answer the reply wrapper writes logs one line naming this request.
    let log = reply::RequestScope::enter();
    // An upload into a session's blobs is the one body bigger than a JSON request.
    // Until the bearer is checked a connection is anyone's: its head and a small body must arrive
    // by one deadline, and a larger body waits for the bearer. Writes are bounded for every
    // connection, so a client that stops reading ends.
    let deadline = Some(Instant::now() + server.limits.read);
    let _ = stream.set_write_timeout(Some(server.limits.write));
    let mut head = match crate::browser::http::read_head(stream, deadline) {
        Ok(h) => h,
        Err(r) => return openai_error(stream, r.status, &r.why),
    };
    if head.len() <= PRE_AUTH_BODY
        && let Err(r) = head.read_body(stream, PRE_AUTH_BODY, deadline)
    {
        return openai_error(stream, r.status, &r.why);
    }
    let _ = stream.set_read_timeout(Some(server.limits.read));
    log.set(&head.req.method, &head.req.path);
    let path_owned = head.req.path.split('?').next().unwrap_or("").to_string();
    let path = path_owned.as_str();
    let unauthenticated = matches!(
        path,
        PATH_PAIR_START
            | PATH_PAIR_POLL
            | PATH_PAIR_CANCEL
            | PATH_OPERATOR_LOOKUP
            | PATH_OPERATOR_APPROVE
            | PATH_OPERATOR_DENY
            | PATH_OPERATOR_LINKS
            | PATH_OPERATOR_REVOKE
            | PATH_INFO
            | PATH_WK_PR
            | PATH_WK_AS
    );
    if unauthenticated && !head.body_read() {
        return openai_error(
            stream,
            413,
            &format!(
                "the request body is {} bytes and a route without a bearer takes at most \
                 {PRE_AUTH_BODY}",
                head.len()
            ),
        );
    }
    let req = &head.req;
    // Pairing's two doors first: the client half needs no bearer (its device secret is the
    // credential), the operator half needs the operator secret, and neither is the token file's.
    match path {
        PATH_PAIR_START | PATH_PAIR_POLL | PATH_PAIR_CANCEL => {
            if req.method != "POST" {
                return openai_error(stream, 405, "wrong method");
            }
            return match path {
                PATH_PAIR_START => {
                    let ip = stream
                        .peer_addr()
                        .map(|a| a.ip().to_string())
                        .unwrap_or_default();
                    pair_start_route(stream, server, &req.body, &ip)
                }
                PATH_PAIR_POLL => pair_poll_route(stream, server, &req.body),
                _ => pair_cancel_route(stream, server, &req.body),
            };
        }
        PATH_OPERATOR_LOOKUP
        | PATH_OPERATOR_APPROVE
        | PATH_OPERATOR_DENY
        | PATH_OPERATOR_LINKS
        | PATH_OPERATOR_REVOKE => return operator_route(stream, server, req, path),
        // The discovery routes next, and unauthenticated: `GET /v1/info` names no session, and a
        // client reading its way into an OAuth flow is by definition one that has no token yet
        // (`docs/protocol/auth.md` Discovery).
        PATH_INFO | PATH_WK_PR | PATH_WK_AS => {
            if req.method != "GET" {
                return openai_error(stream, 405, "wrong method");
            }
            let base = base_url(stream, req);
            return match path {
                PATH_INFO => info_route(stream, server, &base),
                PATH_WK_PR => protected_resource_route(stream, &base),
                _ => authorization_server_route(stream, &base),
            };
        }
        _ => {}
    }
    let given = crate::web::bearer(req.header("authorization"))
        .unwrap_or_default()
        .to_string();
    let given = given.as_str();
    let Some((label, owner)) = server.authorize_with_owner(given) else {
        // The body is the one this route has always answered with and `401` keeps it: the
        // challenge is the only thing added (`docs/protocol/auth.md`, step 1).
        return openai_error_header(
            stream,
            401,
            &reply::challenge(&base_url(stream, req)),
            if given.is_empty() {
                "no bearer token: send `Authorization: Bearer <token>`"
            } else {
                "the bearer token is not this server's"
            },
        );
    };
    pre_auth.take();
    // Only an owner may upload a session blob, so only an owner's body may be that large.
    let blob_upload =
        req.method == "POST" && path.starts_with("/v1/sessions/") && path.ends_with("/blobs");
    let max_body = if owner && blob_upload {
        blobs::MAX_BLOB_UPLOAD
    } else {
        MAX_BODY
    };
    if let Err(r) = head.read_body(stream, max_body, None) {
        return openai_error(stream, r.status, &r.why);
    }
    // The request is whole: a websocket or a long stream reads on its own clock.
    let _ = stream.set_read_timeout(None);
    let req = head.req;
    if path == term::PATH_TERM {
        return term_route(stream, server, &req, &label, owner);
    }
    if let Some(hub) = &server.hub
        && hub::route(stream, server, hub, &req, path, &label, owner)
    {
        return;
    }
    // The Stop button is the one route under `/v1/sessions/` that is not an owner's alone: any
    // token that may chat may stop, so it is answered before the owner gate.
    if let Some(model) = interrupt_target(path) {
        if req.method != "POST" {
            return openai_error(stream, 405, "wrong method");
        }
        return interrupt_route(stream, server, &label, owner, &model);
    }
    let owner_path = matches!(path, PATH_SESSIONS | PATH_HOSTS | PATH_FOLDERS | PATH_SEATS)
        || path == folder_check::PATH_FOLDERS_CHECK
        || path.starts_with(projects::PATH_PROJECTS)
        || path.starts_with(packages::PATH_PACKAGES)
        || path.starts_with("/v1/sessions/")
        || path.starts_with(PATH_ROOMS)
        || path.starts_with("/v1/seats/")
        || path.starts_with(PATH_ATTENTION)
        || path.starts_with(claude_code::PATH_CLAUDE_CODE_SESSIONS);
    if owner_path && !require_owner(stream, owner) {
        return;
    }
    if claude_code::route(stream, server, &req.method, path, &req.path) {
        return;
    }
    if let Some(route) = projects::route_of(path) {
        use projects::Route;
        return match (req.method.as_str(), route) {
            ("GET", Route::List) => projects::list_route(
                stream,
                server,
                query_param(&req.path, "all").is_some_and(|v| v == "1" || v == "true"),
            ),
            ("POST", Route::List) => projects::create_route(stream, server, &req.body),
            ("GET", Route::One(name)) => projects::one_route(stream, server, &name),
            ("PATCH", Route::One(name)) => projects::patch_route(stream, server, &name, &req.body),
            ("PUT", Route::One(name)) => projects::put_route(stream, server, &name, &req.body),
            ("POST", Route::Repos(name)) => {
                projects::repo_link_route(stream, server, &name, &req.body, true)
            }
            ("DELETE", Route::Repos(name)) => {
                projects::repo_link_route(stream, server, &name, &req.body, false)
            }
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if let Some(id) = packages::route_of(path) {
        return packages::route(stream, server, &req.method, id.as_deref());
    }
    if path == folder_check::PATH_FOLDERS_CHECK {
        return match req.method.as_str() {
            "POST" => folder_check::route(stream, server, &req.body),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // The box's rooms: the operator's own reading of them, their line, and the live stream.
    if path == PATH_ROOMS_EVENTS {
        return match req.method.as_str() {
            "GET" => rooms_events_route(stream, server),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if path == PATH_ROOMS_WHO {
        return match req.method.as_str() {
            "GET" => rooms_who_route(stream, server, &req.path),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if path == PATH_ROOMS_ANNOUNCEMENTS {
        return match req.method.as_str() {
            "GET" => rooms_announcements_route(stream, server),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if marks::route(stream, server, &req.method, path, &req.path, &req.body) {
        return;
    }
    if path == PATH_ROOMS_READ {
        return match req.method.as_str() {
            "GET" => reply::json(
                stream,
                200,
                None,
                &read_marks::marks_json(&server.read_marks.get(&label)),
            ),
            "POST" => rooms_marks_route(stream, server, &label, &req.body),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if path == PATH_ATTENTION {
        return match req.method.as_str() {
            "GET" => attention::attention_route(stream, server),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if path == PATH_ROOMS_BLOBS {
        return match req.method.as_str() {
            "POST" => rooms_blob_upload_route(stream, server, &req),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if let Some(id) = room_blob_path(path) {
        return match req.method.as_str() {
            "GET" | "HEAD" => rooms_blob_route(stream, server, id, &req),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if let Some(room) = room_path(path) {
        return match req.method.as_str() {
            "GET" => rooms_read_route(stream, server, &room, &req.path),
            "POST" => rooms_post_route(stream, server, &room, &req.body),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // The seats routes, owner-only like the rooms above. A seat id is `<host>/<local>` and
    // may carry a `/`, so the tail names the route and everything before it is the id.
    if path == PATH_SEATS_EVENTS {
        return match req.method.as_str() {
            "GET" => seats::events_route(stream, server),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if let Some(rest) = path.strip_prefix("/v1/seats/") {
        if let Some(id) = rest.strip_suffix(SEAT_TODO_ANSWER_TAIL) {
            let id = decode_segment(id);
            return match req.method.as_str() {
                "POST" => seats::todos_answer_route(stream, server, &id, &label, &req.body),
                _ => openai_error(stream, 405, "wrong method"),
            };
        }
        if let Some(id) = rest.strip_suffix(SEAT_TODOS_TAIL) {
            let id = decode_segment(id);
            return match req.method.as_str() {
                "GET" => seats::todos_route(stream, server, &id, &req.path),
                "POST" => seats::todos_post_route(stream, server, &id, &label, &req.body),
                "PATCH" => seats::todos_move_route(stream, server, &id, &label, &req.body),
                _ => openai_error(stream, 405, "wrong method"),
            };
        }
        if let Some(id) = rest.strip_suffix(SEAT_MESSAGES_TAIL) {
            let id = decode_segment(id);
            return match req.method.as_str() {
                "GET" => seats::messages_read_route(stream, server, &id, &req.path),
                "POST" => seats::messages_post_route(stream, server, &id, &req.body),
                _ => openai_error(stream, 405, "wrong method"),
            };
        }
        return openai_error(stream, 404, &format!("no route {}", req.path));
    }
    // `/v1/sessions/<model>/blobs[/<id>]`: a session's blobs by content id (`mod blobs`). Bytes a
    // session's rows name need `media:read` on top of the owner gate above.
    if let Some(rest) = path.strip_prefix("/v1/sessions/")
        && let Some((model, tail)) = rest.split_once("/blobs")
        && !model.is_empty()
        && !model.contains('/')
    {
        let model = decode_segment(model);
        return match (req.method.as_str(), tail) {
            ("POST", "") => blob_upload_route(stream, server, &model, &req),
            ("GET" | "HEAD", tail) if tail.len() > 1 && tail.starts_with('/') => {
                if !require_scope(stream, server, given, SCOPE_MEDIA_READ) {
                    return;
                }
                blob_route(stream, server, &model, &tail[1..], &req, &label)
            }
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    if let Some((model, tail)) = session_verb_path(path) {
        return match (req.method.as_str(), tail) {
            ("GET", SESSION_VERBS_TAIL) => verbs_route(stream, server, model),
            ("POST", SESSION_VERB_TAIL) => verb_route(stream, server, &label, model, &req.body),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // `/v1/sessions/<id>/wake`: a session id is one path segment, so anything longer is no route.
    if let Some(rest) = path.strip_prefix("/v1/sessions/")
        && let Some(id) = rest.strip_suffix("/wake")
        && !id.is_empty()
        && !id.contains('/')
    {
        return match req.method.as_str() {
            // The wake route reads the store by id, not through `resolve_exposed`, so it decodes here.
            "POST" => sessions_wake_route(stream, server, &decode_segment(id), &req.body),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // The read-only session routes sit beside the verbs menu, behind the same owner gate as
    // every other path under `/v1/sessions/`: what a session is doing right now, where it
    // stands on the ladder a chat shows as three points, what its queue is holding, and the
    // conversation it already had. The model and mode routes hang here too, addressed by the
    // segment a completion's `model` names the session by.
    if let Some((model, tail)) = session_action_path(path) {
        return match (req.method.as_str(), tail) {
            ("GET", SESSION_STATUS_TAIL) => status_route(stream, server, model),
            ("GET", SESSION_MODES_TAIL) => modes_route(stream, server, model),
            // A replay is the whole conversation, not the one message a chat that started it
            // may see, so it is behind the owner gate like the two above it.
            ("GET", SESSION_HISTORY_TAIL) => history_route(stream, server, model, &req.path),
            ("GET", SESSION_QUEUE_TAIL) => queue_route(stream, server, model),
            ("GET", SESSION_MODELS_TAIL) => session_models_route(stream, server, model),
            ("POST", SESSION_MODEL_TAIL) => session_model_route(stream, server, model, &req.body),
            ("POST", SESSION_MODE_TAIL) => {
                session_mode_route(stream, server, &label, model, &req.body)
            }
            // The page saying whether a person is looking at it. Its own POST rather than a verb:
            // a focus change is not a line somebody typed, and it answers nothing but itself.
            ("POST", SESSION_VISIBILITY_TAIL) => {
                session_visibility_route(stream, server, &label, model, &req.body)
            }
            // S13: the selection every head of the session shares.
            ("GET" | "PUT" | "DELETE", SESSION_SELECTION_TAIL) => selection::selection_route(
                stream,
                server,
                &label,
                model,
                &req.method,
                &req.path,
                &req.body,
            ),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // `/v1/sessions/<model>/queue/<row id>`: the named take-back. Deeper than the read, so it
    // is its own shape; the owner gate above already covers it.
    if let Some((model, id)) = session_queue_id_path(path) {
        return match req.method.as_str() {
            "DELETE" => queue_withdraw_route(stream, server, model, id),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // The children routes and the board sit behind the same owner gate: a chat sees the subagents
    // the session it addresses spawned, and the board its person keeps.
    if let Some((model, deep)) = session_deep_path(path) {
        let model = decode_segment(model);
        return match (req.method.as_str(), deep) {
            ("GET", Deep::Children) => session_children_route(stream, server, &model),
            ("GET", Deep::Child(child)) => child_transcript_route(
                stream,
                server,
                &model,
                &decode_segment(child),
                &req.path,
                &label,
            ),
            ("GET", Deep::Todos) => board_read_route(stream, server, &model, &label),
            ("POST", Deep::Todos) => board_add_row_route(stream, server, &model, &label, &req.body),
            ("PATCH", Deep::Todos) => {
                board_move_row_route(stream, server, &model, &label, &req.body)
            }
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // `/v1/sessions/<model>/tool/<call_id>`: the whole of one call the fence only previewed. A
    // call id is one path segment, so anything longer is no route.
    if let Some(rest) = path.strip_prefix("/v1/sessions/")
        && let Some((model, call_id)) = rest.split_once("/tool/")
        && !model.is_empty()
        && !call_id.is_empty()
        && !call_id.contains('/')
    {
        return match req.method.as_str() {
            "GET" => tool_payload_route(stream, server, &decode_segment(model), call_id, &label),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    // `/v1/sessions/<model>/media/<id>`: the bytes one `letibot-media` fence named. The owner gate
    // above already covers every path under `/v1/sessions/`, so they are an owner's alone, and a
    // media id is one path segment like a call id.
    if let Some(rest) = path.strip_prefix("/v1/sessions/")
        && let Some((model, media_id)) = rest.split_once("/media/")
        && !model.is_empty()
        && !media_id.is_empty()
        && !media_id.contains('/')
    {
        if !require_scope(stream, server, given, SCOPE_MEDIA_READ) {
            return;
        }
        return match req.method.as_str() {
            "GET" | "HEAD" => media_route(
                stream,
                server,
                &decode_segment(model),
                media_id,
                &req,
                &label,
            ),
            _ => openai_error(stream, 405, "wrong method"),
        };
    }
    match (req.method.as_str(), path) {
        ("GET", PATH_MODELS) => models_route(stream, server, &label, owner),
        ("GET", PATH_SESSIONS) => sessions_route(stream, server, &req.path),
        ("POST", PATH_SESSIONS) => sessions_start_route(stream, server, &label, &req.body),
        ("GET", PATH_HOSTS) => hosts_route(stream),
        ("GET", PATH_FOLDERS) => folders_route(stream, server),
        ("GET", PATH_ROOMS) => rooms_list_route(stream, server, &label, &req.path),
        ("GET", PATH_SEATS) => seats::list_route(stream, server, &req.path),
        ("GET", PATH_CARDS) => cards_route(stream, server, &label, owner, &req.path),
        ("POST", PATH_CARDS_ANSWER) => cards_answer_route(stream, server, &label, owner, &req.body),
        ("POST", PATH_CARDS_SECRET) => cards_secret_route(stream, server, &label, owner, &req.body),
        ("POST", PATH_CHAT) => chat_route(stream, server, &label, owner, &req.body),
        (_, PATH_MODELS | PATH_CARDS | PATH_SESSIONS | PATH_HOSTS | PATH_FOLDERS | PATH_ROOMS) => {
            openai_error(stream, 405, "wrong method")
        }
        (_, PATH_SEATS) => openai_error(stream, 405, "wrong method"),
        (_, PATH_CHAT | PATH_CARDS_ANSWER | PATH_CARDS_SECRET) => {
            openai_error(stream, 405, "wrong method")
        }
        _ => openai_error(stream, 404, &format!("no route {}", req.path)),
    }
}

/// This server's own base URL as the requester sees it, for the absolute URLs the discovery
/// documents and the `401` challenge must carry: the `Host` it asked with, or the address it
/// reached when the request named none. The scheme is `http` because that is what this server
/// speaks; behind a TLS terminator the host is still right and the operator's proxy carries the
/// rest.
fn base_url(stream: &TcpStream, req: &crate::browser::http::Request) -> String {
    let local = || {
        stream
            .local_addr()
            .ok()
            .map(|a| a.to_string())
            .unwrap_or_else(|| "localhost".to_string())
    };
    let said = req
        .header("host")
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_string)
        .unwrap_or_else(local);
    // Only what an authority is made of, and no quote: the value goes into a `quoted-string` and
    // into JSON, and a `Host` is the client's word about the world, not this server's.
    let clean: String = said
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        .take(256)
        .collect();
    // A `Host` that filters to nothing is not an authority, and a made-up host is worse than the
    // socket's own address: the client is holding a response from exactly that socket.
    let clean = if clean.is_empty() { local() } else { clean };
    format!("http://{clean}")
}

/// Every fence this server writes, at the version it writes it at - `/v1/info`'s `fences`. The
/// numbers are the constants the fence builders use, so the answer cannot name a version the wire
/// does not carry. `letibot-tool` is 1 and not 2: the bump was reverted so a deployed chat keeps
/// parsing it (`TOOL_FENCE_VERSION`).
fn fence_versions() -> Value {
    letibot_wire::fence_versions()
}

/// The stable NAMES of the routes this server answers (`docs/protocol/versioning.md` PROPOSED 1):
/// names, never paths, so a path may move under a client that knows the name. What is here is what
/// exists today - step 2's authorization endpoints are not routes yet and are not named here. The
/// two `/.well-known/…` documents are not either: their URIs are fixed by their RFCs, which is the
/// whole reason `routes` holds names rather than paths.
use letibot_wire::ROUTE_NAMES;
use letibot_wire::contract::{Card, CardOption as WireOption, Described};

/// `GET /v1/info` (`docs/protocol/versioning.md` PROPOSED 1 and 5; Q15 and Q16): the protocol
/// version, the build, the box, the fences, the route names and the floor a client may not be
/// older than. Unauthenticated - it names no session and no secret - and it answers for the box.
fn info_route(stream: &mut TcpStream, server: &Server, base: &str) {
    reply::json(
        stream,
        200,
        None,
        &json!({
            "protocol": HEAD_API_PROTOCOL,
            "oldest_client": HEAD_API_OLDEST_CLIENT,
            // The stamp `exe_stamp` compares, so a bug report and a stale-binary refusal name the
            // same build: `v<version>+<commit>`, and `+unknown` for a build with no commit.
            "build": crate::exe_stamp::mine(),
            "box": server.host,
            "fences": fence_versions(),
            "routes": ROUTE_NAMES,
            // No scope is enforced today: what a token may reach is the whole of it, and the
            // `owner` bit is a marker on a file line, not a scope. Step 2 introduces scopes
            // (`docs/protocol/auth.md`), and until then an empty set is the honest answer.
            "scopes_supported": [],
            "auth": {
                // An opaque string from the token file or from pairing. Nothing here signs
                // anything, expires anything, or introspects anything.
                "bearer": "opaque",
                "authorization_servers": [base],
            },
        }),
    );
}

/// `GET /.well-known/oauth-protected-resource` (RFC 9728): what resource this is and which issuer
/// its tokens come from. The `scope` parameter of the `401` challenge is absent because there is
/// no scope to name, and `scopes_supported` says so rather than staying quiet about it.
fn protected_resource_route(stream: &mut TcpStream, base: &str) {
    reply::json(
        stream,
        200,
        None,
        &json!({
            "resource": format!("{base}/"),
            // The box itself: it is what hands out the bearer today, through pairing or the
            // operator's token file. RFC 9728 makes this member REQUIRED, and naming no server
            // would be a document that answers the one question it exists to answer with silence.
            "authorization_servers": [base],
            "resource_name": "letibot head-api",
            // The bearer goes in the header and nowhere else: MCP forbids a token in the URI
            // query, and this server reads only the header.
            "bearer_methods_supported": ["header"],
            "scopes_supported": [],
        }),
    );
}

/// `GET /.well-known/oauth-authorization-server` (RFC 8414): the ISSUER and no endpoint. There is
/// no `/authorize`, `/token` or other flow yet (step 2, `docs/protocol/auth.md`), and naming them
/// would point a client at a 404. The two REQUIRED members are empty; `note` says how a token is
/// actually got on this box.
fn authorization_server_route(stream: &mut TcpStream, base: &str) {
    reply::json(
        stream,
        200,
        None,
        &json!({
            "issuer": base,
            "response_types_supported": [],
            "grant_types_supported": [],
            "note": "no OAuth authorization endpoint is served by this box yet: a bearer token \
                     comes from `POST /v1/pair/start` or from the operator's token file \
                     (`letibot-mcp head-api --token-file`). The plan for the endpoints is step 2 \
                     of docs/protocol/auth.md.",
        }),
    );
}

/// The JSON body of a pairing request, or the sentence saying it is not one.
fn json_body(body: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(body).map_err(|e| format!("the body is not JSON: {e}"))
}

/// The `{error:{code,message}}` shape the session routes answer with.
/// `GET /v1/term`: off unless `--term`, then owner only; the upgrade and the pty are [`term`]'s.
fn term_route(
    stream: &mut TcpStream,
    server: &Server,
    req: &crate::browser::http::Request,
    label: &str,
    owner: bool,
) {
    if !server.term {
        return api_error(
            stream,
            404,
            "term_off",
            "this head-api serves no terminal: it was started without `--term`",
        );
    }
    if req.method != "GET" {
        return openai_error(stream, 405, "wrong method");
    }
    if !require_owner(stream, owner) {
        return;
    }
    let prepared = match term::prepare(req) {
        Ok(p) => p,
        Err(r) => return api_error(stream, r.status, r.code, &r.message),
    };
    let cmd = match term::command_for(&prepared.target) {
        Ok(c) => c,
        Err(why) => return api_error(stream, 503, "term_unavailable", &why),
    };
    match stream.try_clone() {
        Ok(s) => term::serve(s, prepared, label, &server.host, cmd),
        Err(e) => api_error(stream, 500, "term_unavailable", &e.to_string()),
    }
}

fn api_error(stream: &mut TcpStream, status: u16, code: &str, message: &str) {
    reply::json(
        stream,
        status,
        None,
        &with_known_issue(json!({ "error": { "code": code, "message": message } })),
    );
}

/// The body with `error.known_issue` added when the operator's file names its code.
fn with_known_issue(mut body: Value) -> Value {
    known_issues::annotate(&mut body["error"]);
    body
}

/// Refuse a token whose line narrows it to scopes without `scope`; true when the caller may go on.
fn require_scope(stream: &mut TcpStream, server: &Server, given: &str, scope: &str) -> bool {
    if server.allows(given, scope) {
        return true;
    }
    api_error(
        stream,
        403,
        "insufficient_scope",
        &format!("this token's line does not carry `{scope}`"),
    );
    false
}

/// Refuse a valid token that is not marked `owner`; true when the caller may go on.
fn require_owner(stream: &mut TcpStream, owner: bool) -> bool {
    if owner {
        return true;
    }
    api_error(
        stream,
        403,
        "not_owner",
        "this token is not marked owner: only an owner line may list, start or wake sessions",
    );
    false
}

/// The `code` field of an operator request, trimmed and required.
fn code_of(v: &Value) -> Result<&str, String> {
    let code = v.get("code").and_then(Value::as_str).unwrap_or("");
    if code.trim().is_empty() {
        Err("`code` is required (e.g. `K7Q-4FX`)".into())
    } else {
        Ok(code.trim())
    }
}

fn pair_start_route(stream: &mut TcpStream, server: &Server, body: &[u8], ip: &str) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let client = v.get("client").and_then(Value::as_str).unwrap_or_default();
    let hint = v.get("account_hint").and_then(Value::as_str);
    let started = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        match p.start(ip, client, hint, pair::Pairing::now()) {
            Ok(s) => s,
            Err(e) => return openai_error(stream, e.status(), &e.message()),
        }
    };
    reply::json(
        stream,
        200,
        None,
        &json!({
            "code": started.code,
            "device_secret": started.device_secret,
            "expires_in": started.expires_in,
            "interval": started.interval,
        }),
    );
}

fn device_secret_of(v: &Value) -> Result<&str, String> {
    let secret = v.get("device_secret").and_then(Value::as_str).unwrap_or("");
    if secret.trim().is_empty() {
        Err("`device_secret` is required".into())
    } else {
        Ok(secret.trim())
    }
}

fn pair_poll_route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let secret = match device_secret_of(&v) {
        Ok(s) => s,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let poll = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        p.poll(secret, pair::Pairing::now())
    };
    match poll {
        Ok(pair::Poll::Pending { interval }) => reply::json(
            stream,
            200,
            None,
            &json!({ "state": "pending", "interval": interval }),
        ),
        Ok(pair::Poll::Approved { token, label }) => reply::json(
            stream,
            200,
            None,
            &json!({ "state": "approved", "token": token, "label": label }),
        ),
        Ok(pair::Poll::Expired) => reply::json(stream, 200, None, &json!({ "state": "expired" })),
        Ok(pair::Poll::Denied { reason }) => reply::json(
            stream,
            200,
            None,
            &json!({ "state": "denied", "reason": reason }),
        ),
        Err(e) => openai_error(stream, e.status(), &e.message()),
    }
}

fn pair_cancel_route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let secret = match device_secret_of(&v) {
        Ok(s) => s,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let phase = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        p.cancel(secret, pair::Pairing::now())
    };
    match phase {
        Ok(phase) => reply::json(stream, 200, None, &json!({ "state": phase.word() })),
        Err(e) => openai_error(stream, e.status(), &e.message()),
    }
}

/// The operator's half of pairing: a secret only the local operator's files hold. Every route
/// needs `Authorization: Bearer <operator_secret>` and refuses without it before looking at the
/// body.
fn operator_route(
    stream: &mut TcpStream,
    server: &Server,
    req: &crate::browser::http::Request,
    path: &str,
) {
    let given = crate::web::bearer(req.header("authorization")).unwrap_or_default();
    let allowed = server.operator.as_deref().is_some_and(|want| {
        !given.is_empty() && crate::browser::same(given.as_bytes(), want.as_bytes())
    });
    if !allowed {
        // The operator secret is not a bearer token of this server's, but the challenge still
        // says where the metadata of the resource being refused is: every `401` carries it.
        return openai_error_header(
            stream,
            401,
            &reply::challenge(&base_url(stream, req)),
            "operator secret required: send the secret from head-api.json as `Authorization: \
             Bearer <secret>`",
        );
    }
    match (req.method.as_str(), path) {
        ("POST", PATH_OPERATOR_LOOKUP) => operator_lookup_route(stream, server, &req.body),
        ("POST", PATH_OPERATOR_APPROVE) => operator_approve_route(stream, server, &req.body),
        ("POST", PATH_OPERATOR_DENY) => operator_deny_route(stream, server, &req.body),
        ("GET", PATH_OPERATOR_LINKS) => operator_links_route(stream, server),
        ("POST", PATH_OPERATOR_REVOKE) => operator_revoke_route(stream, server, &req.body),
        _ => openai_error(stream, 405, "wrong method"),
    }
}

fn operator_lookup_route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let code = match code_of(&v) {
        Ok(c) => c,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let info = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        p.lookup(code, pair::Pairing::now())
    };
    match info {
        Ok(info) => reply::json(
            stream,
            200,
            None,
            &json!({
                "code": info.code,
                "client": info.client,
                "account_hint": info.account_hint,
                "expires_in": info.expires_in,
                "state": info.phase.word(),
            }),
        ),
        Err(e) => openai_error(stream, e.status(), &e.message()),
    }
}

fn operator_approve_route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let code = match code_of(&v) {
        Ok(c) => c,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let now = pair::Pairing::now();
    // The label first (it validates the code), never holding the pairing lock across the file
    // write: revoke takes the file first, and one order keeps a deadlock out of reach.
    let label = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        match p.label_of(code, now) {
            Ok(l) => l,
            Err(e) => return openai_error(stream, e.status(), &e.message()),
        }
    };
    let token = random_hex(32);
    let created = pair::utc_day(now);
    if let Err(why) = server.tokens.append(&label, &token, &created) {
        return openai_error(
            stream,
            500,
            &format!("the token file could not be written: {why}"),
        );
    }
    let marked = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        p.mark_approved(code, &token, &label, now)
    };
    if let Err(e) = marked {
        // The line this approval wrote is ours to take back: a token in the file no poll can
        // ever hand out is a line an operator would have to find by hand.
        let _ = server.tokens.remove_token(&token);
        return openai_error(stream, e.status(), &e.message());
    }
    reply::json(
        stream,
        200,
        None,
        &json!({ "label": label, "created": created }),
    );
}

fn operator_deny_route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let code = match code_of(&v) {
        Ok(c) => c,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let phase = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        p.deny(code, pair::Pairing::now())
    };
    match phase {
        Ok(phase) => reply::json(stream, 200, None, &json!({ "state": phase.word() })),
        Err(e) => openai_error(stream, e.status(), &e.message()),
    }
}

fn operator_links_route(stream: &mut TcpStream, server: &Server) {
    let links: Vec<Value> = server
        .tokens
        .snapshot()
        .iter()
        .map(|t| json!({ "label": t.label, "created": t.created }))
        .collect();
    reply::json(stream, 200, None, &json!({ "links": links }));
}

fn operator_revoke_route(stream: &mut TcpStream, server: &Server, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let label = v.get("label").and_then(Value::as_str).unwrap_or("").trim();
    if label.is_empty() {
        return openai_error(stream, 400, "`label` is required");
    }
    let gone = match server.tokens.remove_label(label) {
        Ok(g) => g,
        Err(why) => return openai_error(stream, 500, &why),
    };
    let denied = {
        let mut p = server.pairing.lock().unwrap_or_else(|e| e.into_inner());
        gone.iter().map(|l| p.deny_label(l)).sum::<usize>()
    };
    reply::json(
        stream,
        200,
        None,
        &json!({ "revoked": gone.len(), "labels": gone, "denied": denied }),
    );
}

fn models_route(stream: &mut TcpStream, server: &Server, label: &str, owner: bool) {
    match box_models_json(server) {
        Ok(mut body) => {
            keep_reachable(server, label, owner, &mut body);
            reply::json(stream, 200, None, &body)
        }
        Err(why) => openai_error(stream, 500, &why),
    }
}

/// Drop the `/v1/models` rows this token may not reach.
pub(crate) fn keep_reachable(server: &Server, label: &str, owner: bool, body: &mut Value) {
    if owner {
        return;
    }
    if let Some(rows) = body["data"].as_array_mut() {
        rows.retain(|r| {
            let id = r["id"].as_str().unwrap_or_default();
            let session = r["session_id"].as_str().unwrap_or_default();
            server.reaches(label, owner, &[session, id])
        });
    }
}

/// This box's `GET /v1/models` body.
fn box_models_json(server: &Server) -> Result<Value, String> {
    let rows = model_rows(&server.store, &server.rundir, &server.host)?;
    server.names.saw(
        rows.iter()
            .map(|r| (r.model_id.as_str(), r.session_id.as_str())),
        now_ms(),
    );
    let projector = projects::Projector::of_server(server);
    let mut data: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut row = json!({
                "id": r.model_id,
                "object": "model",
                "created": r.created_ms / 1000,
                "owned_by": "letibot",
                "session_id": r.session_id,
                // Additive: a chat that does not know the key lists the model as it
                // always did; one that does says "stopped" instead of hiding the model.
                "state": if r.running { "running" } else { "stopped" },
            });
            // Additive, as `GET /v1/sessions` spells it: the project the session is in.
            row["project"] = json!(projector.of_session(&r.host, &r.workspace).map(|h| h.name));
            put_stale(&mut row, r.stale);
            row
        })
        .collect();
    // Additive rows: the Claude Code models a chat may START a session on, after the sessions.
    // Whether the box runs the engine is the server's answer, not this call's environment: the
    // engine's `PATH` read in production, a pinned word in a test.
    if (server.claude_available)() {
        data.extend(claude_rows(&letibot_harnessd::claude_engine::listed()));
    }
    Ok(json!({ "object": "list", "data": data }))
}

/// The Claude Code rows of `GET /v1/models`, one per entry the daemon's picker lists: the id a
/// `POST /v1/sessions {"model": …}` starts a session on, the label a person reads, and no
/// `session_id`, since a completion cannot speak to an engine. `created` is `0`, so the sessions
/// sort above them.
fn claude_rows(entries: &[letibot_harnessd::claude_engine::Entry]) -> Vec<Value> {
    entries
        .iter()
        .map(|e| {
            json!({
                "id": e.name,
                "object": "model",
                "created": 0,
                "owned_by": "letibot",
                "engine": "claude-code",
                "label": e.label,
                "facts": e.facts,
            })
        })
        .collect()
}

/// `GET /v1/sessions` - the operator's sessions panel: by default the top-level conversations with
/// `/remote-control` on, the ones a remote operator can act on. Subagents, shadows, review work,
/// unexposed sessions and anything archived are left out - both of the panel's store reads skip an
/// archived row - so `?archived=1` shows through only beside `?all=1`, the head's own list, which
/// it then widens to the archived top-level rows as well.
fn sessions_route(stream: &mut TcpStream, server: &Server, path_and_query: &str) {
    match sessions_list_json(server, path_and_query) {
        Ok(body) => reply::json(stream, 200, None, &body),
        Err((status, code, why)) => api_error(stream, status, code, &why),
    }
}

/// This box's `GET /v1/sessions` body for `path_and_query`.
fn sessions_list_json(
    server: &Server,
    path_and_query: &str,
) -> Result<Value, (u16, &'static str, String)> {
    let archived = query_param(path_and_query, "archived").is_some_and(|v| v == "1");
    let all = query_param(path_and_query, "all").is_some_and(|v| v == "1");
    let rows = crate::fleet::head_rows_cached(
        &server.store,
        &server.rundir,
        &server.host,
        archived,
        crate::fleet::ATTACH_TIMEOUT,
    )
    .map_err(|why| (500, "store_unreadable", why))?;
    // The panel's own test is the store's row, not the head's: the same words `--continue`
    // and the sidebar read, so a session cannot be in one list and not the other.
    let picked = if all {
        None
    } else {
        Some(panel_rows(&server.store, &rows).map_err(|why| (500, "store_unreadable", why))?)
    };
    server.names.saw(
        rows.iter().map(|r| (r.model_id.as_str(), r.id.as_str())),
        now_ms(),
    );
    let projector = projects::Projector::of_server(server);
    let sessions: Vec<Value> = rows
        .iter()
        .filter(|r| picked.as_ref().is_none_or(|ids| ids.contains(&r.id)))
        .map(|r| session_json(r, &projector))
        .collect();
    Ok(json!({ "sessions": sessions }))
}

/// A `GET /v1/sessions` row, with the additive `project` it is in.
fn session_json(row: &crate::fleet::HeadRow, projector: &projects::Projector) -> Value {
    let mut v = row.to_json();
    v["project"] = json!(projector.of_session_row(&v).map(|h| h.name));
    v
}

/// The panel's rows as `GET /v1/sessions` answers them by default.
fn panel_sessions(server: &Server) -> Result<Vec<Value>, String> {
    let rows = crate::fleet::head_rows_cached(
        &server.store,
        &server.rundir,
        &server.host,
        false,
        crate::fleet::ATTACH_TIMEOUT,
    )?;
    let ids = panel_rows(&server.store, &rows)?;
    let projector = projects::Projector::of_server(server);
    Ok(rows
        .iter()
        .filter(|r| ids.contains(&r.id))
        .map(|r| session_json(r, &projector))
        .collect())
}

/// Which of the head's rows belong in the remote-control panel: the ones the head already says are
/// exposed, and the shape a conversation has - `is_operator_top_level`, the one test the launcher,
/// the picker and the sidebar read, applied to the store's own row so the panel cannot disagree
/// with them. A subagent, a shadow and the review queue's work are not a conversation to return to.
/// An archived row is never named here either: `remote_control_sessions` and `list_sessions` each
/// skip what is put away, whatever the caller asked `head_rows` for.
fn panel_rows(
    store_path: &Path,
    rows: &[crate::fleet::HeadRow],
) -> Result<HashSet<String>, String> {
    if !crate::store::exists(store_path) || rows.is_empty() {
        return Ok(HashSet::new());
    }
    let store = crate::store::open_read(store_path, "session", None)
        .map_err(|e| format!("{}: {e}", store_path.display()))?;
    let top: HashSet<String> = store
        .list_sessions()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|s| {
            let origin = s
                .origin
                .as_deref()
                .and_then(letibot_sessionlog::SessionOrigin::parse)
                .unwrap_or_default();
            letibot_sessionlog::is_operator_top_level(&letibot_sessionlog::GroupRow {
                id: &s.id,
                parent: s.parent_session_id.as_deref(),
                origin,
                role: s.role.as_deref(),
                title: s.title.as_deref().unwrap_or_default(),
            })
        })
        .map(|s| s.id.clone())
        .collect();
    Ok(rows
        .iter()
        .filter(|r| r.remote_control && top.contains(&r.id))
        .map(|r| r.id.clone())
        .collect())
}

/// `GET /v1/rooms?read=<room>:<seq>,…` (owner-only): every room the operator may read, with what
/// a sidebar draws. `dm` is not on the list — it is read by name, as the room itself lists rooms.
/// The caller's stored marks count too: each room counts from the later of the two.
fn rooms_list_route(stream: &mut TcpStream, server: &Server, label: &str, path_and_query: &str) {
    let mut marks: std::collections::BTreeMap<String, u64> = server.read_marks.get(label);
    for (room, seq) in list_read_marks(path_and_query) {
        let have = marks.entry(room).or_insert(seq);
        *have = (*have).max(seq);
    }
    let marks: Vec<(String, u64)> = marks
        .into_iter()
        .filter(|(k, _)| !k.starts_with("dm:"))
        .collect();
    match server.rooms.list(&marks) {
        Ok(rows) => reply::json(stream, 200, None, &rows),
        Err(why) => room_error(stream, &why),
    }
}

/// The `read` marks of a list request. Each room is percent-encoded inside the value, because a
/// project room's id holds a `/`, so it is decoded again after the pairs are split.
fn list_read_marks(path_and_query: &str) -> Vec<(String, u64)> {
    query_param(path_and_query, "read")
        .map(|v| rooms::read_marks(&v))
        .unwrap_or_default()
        .into_iter()
        .map(|(room, seq)| (decode_segment(&room).trim().to_string(), seq))
        .collect()
}

/// `POST /v1/rooms/read` `{"marks":{"<room or dm:peer>":<seq>,…}}` (owner-only): move the caller's
/// marks forward, never back, and answer all of them. The ack a chat sends when a line is on screen.
fn rooms_marks_route(stream: &mut TcpStream, server: &Server, label: &str, body: &[u8]) {
    let given = match json_body(body).and_then(|v| read_marks::marks_of_body(&v)) {
        Ok(m) => m,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    match server.read_marks.advance(label, &given) {
        Ok(all) => reply::json(stream, 200, None, &read_marks::marks_json(&all)),
        Err(why) => api_error(stream, 500, "marks_unwritable", &why),
    }
}

/// `GET /v1/rooms/who[?all=1]` (owner-only): the live seats a person can message, one row each.
/// The default list is the seats a person works with; `all` adds the rows the room folds out of it -
/// its own machinery and a seat nobody has heard from for a day - so a chat that folds its agent
/// list has something to offer back. Every row carries the verdicts that fold reads (`infra`, `gone`,
/// `package`, `children_count`, and `parent` where this box's tree names one), spelled as
/// `GET /v1/seats` spells them.
fn rooms_who_route(stream: &mut TcpStream, server: &Server, path_and_query: &str) {
    match server.rooms.who(query_flag(path_and_query, "all")) {
        Ok(mut v) => {
            add_walls(server, &mut v["seats"]);
            add_project_names(server, &mut v["seats"]);
            add_tree_keys(server, &mut v["seats"]);
            reply::json(stream, 200, None, &v)
        }
        Err(why) => room_error(stream, &why),
    }
}

/// `children_count` on every who row, and `parent` where this box's store names one: the two facts a
/// listing a package under the seat that started it folds with. `GET /v1/seats` reads the same store
/// the same way, so one seat answers alike on both routes; a session this store does not hold is on
/// another box, where this bridge has no tree to speak for - its count is 0 and it names no parent.
fn add_tree_keys(server: &Server, seats: &mut Value) {
    let stored = projects::stored_sessions(server);
    let mut children: HashMap<String, usize> = HashMap::new();
    for session in stored.values() {
        if let Some(parent) = session
            .parent_session_id
            .as_deref()
            .filter(|parent| !parent.trim().is_empty())
        {
            *children.entry(parent.to_string()).or_insert(0) += 1;
        }
    }
    for row in seats.as_array_mut().into_iter().flatten() {
        // A row whose seat id does not parse - the operator's own row, a seat on a box whose id the
        // coordinator never saw - has no local session, so it counts none and names none.
        let local = letibot_room::SeatId::parse(row["seat_id"].as_str().unwrap_or(""))
            .map(|id| id.local().to_string())
            .unwrap_or_default();
        row["children_count"] = json!(children.get(&local).copied().unwrap_or(0));
        let parent = stored
            .get(&local)
            .and_then(|session| session.parent_session_id.as_deref())
            .filter(|parent| !parent.trim().is_empty());
        if let Some(parent) = parent {
            let box_ = row["box"].as_str().unwrap_or("");
            row["parent"] = json!(letibot_room::SeatId::of_session(box_, parent).to_string());
        }
    }
}

/// The additive `project_name` on every who row: `project` already holds the room's key.
fn add_project_names(server: &Server, seats: &mut Value) {
    let projector = projects::Projector::of_server(server);
    let stored = projects::stored_sessions(server);
    for row in seats.as_array_mut().into_iter().flatten() {
        let name = projector.of_who_row(row, &stored).map(|h| h.name);
        row["project_name"] = json!(name);
    }
}

/// `ctx` and `at_wall` on every seat row that is a session of this box, from one store read.
fn add_walls(server: &Server, seats: &mut Value) {
    let host = letibot_room::id::seat_host(&crate::channel::data_dir());
    let store = crate::store::exists(&server.store)
        .then(|| crate::store::open_read(&server.store, "session", None).ok())
        .flatten();
    let Some(store) = store else {
        return;
    };
    for row in seats.as_array_mut().into_iter().flatten() {
        let seat_id = row["seat_id"].as_str().unwrap_or("").to_string();
        if let Some(session) = capability::local_session(&seat_id, &host) {
            capability::add_wall(row, store.session(&session).ok().flatten().as_ref());
        }
    }
}

/// `GET /v1/rooms/{room}/messages?since=&last=&thread=&before=` (owner-only): the room's lines,
/// oldest first; `before` pages back under a seq. A read in the room's own rule: it moves no cursor
/// and marks nothing seen.
fn rooms_read_route(stream: &mut TcpStream, server: &Server, room: &str, path_and_query: &str) {
    let since = match query_number(path_and_query, "since") {
        Ok(since) => since.unwrap_or(0),
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let last = match query_number(path_and_query, "last") {
        Ok(last) => last,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let thread = match query_number(path_and_query, "thread") {
        Ok(thread) => thread,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    let before = match query_number(path_and_query, "before") {
        Ok(before) => before,
        Err(why) => return api_error(stream, 400, "invalid_query", &why),
    };
    match server.rooms.read(room, since, last, thread, before) {
        Ok(history) => reply::json(stream, 200, None, &history),
        Err(why) => room_error(stream, &why),
    }
}

/// `POST /v1/rooms/{room}/messages` (owner-only): one line said as the operator, in the same
/// voice the TUI's room pane uses. What the room refuses comes back as the room's own code and
/// sentence; a `kind` this build has no word for is refused before a frame is sent.
///
/// In `dm` the line needs its other party: `to` names the seat, or `thread` names a dm thread's
/// root and the room reads the party off it. A line with neither is refused here: the room's
/// answer for it reads as a room name to fix, not a peer to name.
fn rooms_post_route(stream: &mut TcpStream, server: &Server, room: &str, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    if !v.is_object() {
        return api_error(
            stream,
            400,
            "invalid_request",
            "the body must be a JSON object, e.g. {\"text\":\"the build is green\"}",
        );
    }
    let files = match room_attachments(v.get("attachments")) {
        Ok(files) => files,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    let text = match v.get("text") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        None | Some(Value::Null) | Some(Value::String(_)) if !files.is_empty() => String::new(),
        _ => {
            return api_error(
                stream,
                400,
                "invalid_request",
                "`text` is required: the line to say in the room",
            );
        }
    };
    // Seats read the words, so each picture is named in them too, as a seat's own say names it.
    let text = letibot_tools::builtins::room::referenced(&text, &files)
        .trim()
        .to_string();
    let to = match v.get("to") {
        None | Some(Value::Null) => None,
        Some(Value::String(to)) if to.trim().is_empty() => None,
        Some(Value::String(to)) => Some(to.trim().to_string()),
        Some(_) => {
            return api_error(
                stream,
                400,
                "invalid_request",
                "`to` is the one principal addressed, by name, or absent",
            );
        }
    };
    let thread = match v.get("thread") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => match n.as_u64() {
            Some(thread) => Some(thread),
            None => {
                return api_error(
                    stream,
                    400,
                    "invalid_request",
                    "`thread` is the `seq` of the message this answers, a whole number",
                );
            }
        },
        Some(_) => {
            return api_error(
                stream,
                400,
                "invalid_request",
                "`thread` is the `seq` of the message this answers",
            );
        }
    };
    let kind = match v.get("kind") {
        None | Some(Value::Null) => letibot_room::SayKind::default(),
        Some(Value::String(word)) => match rooms::kind_of(word) {
            Ok(kind) => kind,
            Err(why) => return api_error(stream, 400, "invalid_kind", &why),
        },
        Some(_) => {
            return api_error(
                stream,
                400,
                "invalid_kind",
                "`kind` is a word: `post`, `fyi`, `ask`, `blocker`, `decision` or `announce`",
            );
        }
    };
    let ids = files.into_iter().map(|(id, _)| id).collect();
    if room.trim() == letibot_room::chat::DM_ROOM && to.is_none() && thread.is_none() {
        return api_error(
            stream,
            400,
            "dm_needs_to",
            "a dm needs its other party: put the seat in `to`, or answer one of its threads with \
             `thread` - nothing was sent",
        );
    }
    match server
        .rooms
        .say_with(room, &text, to, thread, kind, Vec::new(), ids)
    {
        Ok(seq) => reply::json(stream, 201, None, &json!({ "seq": seq })),
        Err(why) => room_error(stream, &why),
    }
}

/// A body's `attachments`: up to the room's four blob ids, each a string or `{id, name}`, as
/// `(id, name)`. The name is only the alt text the line's words carry.
fn room_attachments(v: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let list = match v {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err("`attachments` is an array of blob ids".into()),
    };
    if list.len() > letibot_room::chat::MAX_ATTACHMENTS {
        return Err(format!(
            "a line carries at most {} attachments and this one names {}",
            letibot_room::chat::MAX_ATTACHMENTS,
            list.len()
        ));
    }
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let (id, name) = match item {
            Value::String(id) => (id.as_str(), ""),
            Value::Object(o) => (
                o.get("id").and_then(Value::as_str).unwrap_or(""),
                o.get("name").and_then(Value::as_str).unwrap_or(""),
            ),
            _ => ("", ""),
        };
        if !letibot_transcript::blob::is_blob_id(id) {
            return Err(format!(
                "`{id}` is not a blob id: upload the file to {PATH_ROOMS_BLOBS} first"
            ));
        }
        // The alt text sits inside `![...]`: brackets and line breaks would end it early.
        let name: String = name
            .chars()
            .filter(|c| !matches!(c, '[' | ']' | '(' | ')') && !c.is_control())
            .take(80)
            .collect();
        let name = if name.trim().is_empty() {
            "picture".to_string()
        } else {
            name.trim().to_string()
        };
        out.push((id.to_string(), name));
    }
    Ok(out)
}

/// `PATH_ROOMS_BLOBS/<id>`, the id a sha256 hex. Anything else under the prefix is not a blob.
fn room_blob_path(path: &str) -> Option<&str> {
    let id = path.strip_prefix(PATH_ROOMS_BLOBS)?.strip_prefix('/')?;
    letibot_transcript::blob::is_blob_id(id).then_some(id)
}

/// `POST /v1/rooms/blobs` (owner-only): the raw body, one picture or one text file, into the
/// coordinator's blob store. A picture's type is read from the bytes; text needs a `.txt` name and
/// UTF-8 without NUL. Answers the attachment a line names, `{id, mime, name, bytes, w?, h?}`.
fn rooms_blob_upload_route(
    stream: &mut TcpStream,
    server: &Server,
    req: &crate::browser::http::Request,
) {
    if req.body.is_empty() {
        return api_error(stream, 400, "empty_body", "an upload needs a body");
    }
    if req.body.len() > letibot_room::blob::MAX_BLOB {
        return api_error(
            stream,
            413,
            "blob_too_large",
            &format!(
                "the room takes at most {} bytes per file and this one is {}",
                letibot_room::blob::MAX_BLOB,
                req.body.len()
            ),
        );
    }
    let name = req
        .header("x-filename")
        .map(|n| decode_segment(n).trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "picture".to_string());
    let mime = match letibot_transcript::media::sniff_mime("", &req.body) {
        Some(m) if m.starts_with("image/") => m,
        _ if room_text_upload(&name, &req.body) => "text/plain",
        _ => {
            return api_error(
                stream,
                415,
                "bad_mime",
                "a room line carries pictures (png, jpeg, gif or webp) or text named .txt",
            );
        }
    };
    match server.rooms.put_blob(&name, mime, &req.body) {
        Ok(a) => reply::json(stream, 201, None, &json!(a)),
        Err(why) => room_error(stream, &why),
    }
}

/// Text the room may carry: the name says text the way a seat's own upload does, and the bytes
/// are UTF-8 with no NUL, so a binary file renamed `.txt` is still refused.
fn room_text_upload(name: &str, body: &[u8]) -> bool {
    letibot_tools::builtins::room::mime_of(name) == Some("text/plain")
        && !body.contains(&0)
        && std::str::from_utf8(body).is_ok()
}

/// `GET`/`HEAD /v1/rooms/blobs/{id}` (owner-only): one blob's bytes from the coordinator's store.
/// The id is the content, so the answer never changes and is cached as immutable.
fn rooms_blob_route(
    stream: &mut TcpStream,
    server: &Server,
    id: &str,
    req: &crate::browser::http::Request,
) {
    let etag = format!("\"{id}\"");
    if req
        .header("if-none-match")
        .is_some_and(|t| t.trim() == etag)
    {
        let _ = reply::head(
            stream,
            304,
            &format!("ETag: {etag}\r\nCache-Control: private, max-age=31536000, immutable\r\n"),
        );
        return;
    }
    let (attachment, bytes) = match server.rooms.get_blob(id) {
        Ok(got) => got,
        Err(why) => return room_error(stream, &why),
    };
    let lines = format!(
        "Content-Type: {}\r\nContent-Length: {}\r\nETag: {etag}\r\nCache-Control: private, max-age=31536000, immutable\r\nX-Content-Type-Options: nosniff\r\n{}",
        attachment.mime,
        bytes.len(),
        reply::disposition(&attachment.name),
    );
    if reply::head(stream, 200, &lines).is_ok() && req.method != "HEAD" {
        let _ = stream.write_all(&bytes);
    }
    let _ = stream.flush();
}

/// `GET /v1/rooms/announcements` (owner-only): `{announcements: [{room, seq, by, ms, author, ts,
/// text}]}`, every pinned `announce` newest pin first. Unpinning the line is what resolves it.
fn rooms_announcements_route(stream: &mut TcpStream, server: &Server) {
    match server.rooms.announcements() {
        Ok(v) => reply::json(stream, 200, None, &v),
        Err(why) => room_error(stream, &why),
    }
}

/// `GET /v1/rooms/events` (owner-only): every message the operator's rooms say, one `message`
/// event each, and a keepalive comment every 15 s so a client that left is noticed while the
/// room is quiet.
fn rooms_events_route(stream: &mut TcpStream, server: &Server) {
    // The stream is taken before the connection is opened: a line said between the two would
    // otherwise reach no one at all.
    let (id, rx) = server.rooms.subscribe();
    let _off = RoomStream { server, id };
    if let Err(why) = server.rooms.ensure() {
        return room_error(stream, &why);
    }
    let mut open = reply::sse_head(stream).is_ok();
    while open {
        match rx.recv_timeout(rooms::KEEPALIVE) {
            Ok(mut message) => {
                // A pin or a reaction rides the same fan-out, tagged, and goes out as its own event.
                let name = match message.as_object_mut().and_then(|o| o.remove("event")) {
                    Some(Value::String(e)) if e == "mark" => "mark",
                    _ => "message",
                };
                open = crate::browser::http::event(stream, name, &message).is_ok();
            }
            Err(RecvTimeoutError::Timeout) => {
                open = crate::browser::http::heartbeat(stream).is_ok()
            }
            Err(RecvTimeoutError::Disconnected) => open = false,
        }
    }
}

/// Takes one events stream off the room's fan-out when its handler returns, however it returns.
struct RoomStream<'a> {
    server: &'a Server,
    id: u64,
}

impl Drop for RoomStream<'_> {
    fn drop(&mut self) {
        self.server.rooms.unsubscribe(self.id);
    }
}

/// The one answer for a room call that did not answer: the room's own code and its own sentence,
/// so a chat shows what the room said rather than head-api's paraphrase of it.
fn room_error(stream: &mut TcpStream, why: &rooms::RoomError) {
    let (status, code, message) = why.reply();
    api_error(stream, status, &code, &message);
}

/// One optional numeric query parameter: absent (or empty) is `None`, and a word that is not a
/// number is refused by name before the room is asked anything.
fn query_number<T: std::str::FromStr>(
    path_and_query: &str,
    name: &str,
) -> Result<Option<T>, String> {
    match query_param(path_and_query, name) {
        None => Ok(None),
        Some(raw) if raw.trim().is_empty() => Ok(None),
        Some(raw) => raw
            .trim()
            .parse::<T>()
            .map(Some)
            .map_err(|_| format!("`{name}` is not a number: `{raw}`")),
    }
}

/// `PATH_ROOMS/<room>` + `ROOM_MESSAGES_TAIL`, the room percent-decoded: a project room's id is
/// `project/<key>` and carries a `/` of its own, so the room is everything between the two.
fn room_path(path: &str) -> Option<String> {
    let rest = path
        .strip_prefix(PATH_ROOMS)?
        .strip_prefix('/')?
        .strip_suffix(ROOM_MESSAGES_TAIL)?;
    let room = decode_segment(rest).trim().to_string();
    (!room.is_empty()).then_some(room)
}

/// `POST /v1/sessions/<id>/wake {"model"?: "<name>"}` - bring a stored session back into a
/// daemon and make it reachable from LibreChat: its daemon is started on the id when down, the
/// session resumed when an up daemon holds none of it, then `/remote-control on` and, when asked,
/// the model moved. The row answers as `GET /v1/sessions` spells it.
fn sessions_wake_route(stream: &mut TcpStream, server: &Server, id: &str, body: &[u8]) {
    let want = match wake_model(body) {
        Ok(m) => m,
        Err(why) => return api_error(stream, 400, "invalid_request", &why),
    };
    // Resolved before anything is started: a word this box cannot answer to must not wake a
    // session and leave it on the model it was on.
    let model = match want {
        Some(m) => match letibot_harnessd::slash::resolved_model_name(&m, None) {
            Ok(name) => Some(name),
            Err(why) => return api_error(stream, 400, "invalid_model", &why),
        },
        None => None,
    };
    let row = match crate::store::open_read(&server.store, "session", None) {
        Ok(store) => match store.session(id) {
            Ok(Some(row)) => row,
            Ok(None) => {
                return api_error(
                    stream,
                    404,
                    "not_in_store",
                    &format!("{REJECT_NOT_IN_STORE}: {id:?}"),
                );
            }
            Err(e) => return api_error(stream, 500, "store_unreadable", &e.to_string()),
        },
        Err(why) => return api_error(stream, 500, "store_unreadable", &why),
    };
    match wake_session(&server.store, id, &row.workspace_root, model.as_deref()) {
        Ok(Wake::Live) => {}
        // Not a failure, and not to be reported as one: the daemon is up and replaying the
        // conversation. `202` says so, and `GET /v1/sessions/<id>/status` is how the caller sees it
        // arrive.
        Ok(Wake::Waking) => {
            return reply::json(
                stream,
                202,
                None,
                &json!({
                    "waking": true,
                    "session": id,
                    "message": format!(
                        "`{id}` is being resumed and is not live yet; `GET \
                         /v1/sessions/{id}/status` answers `stopped` until it is"
                    ),
                }),
            );
        }
        Err(why) => {
            let (status, code) = if why.starts_with(REJECT_HELD_ELSEWHERE) {
                (409, "held_elsewhere")
            } else if why.starts_with(REJECT_NOT_IN_STORE) {
                (404, "not_in_store")
            } else {
                (502, "wake_failed")
            };
            return api_error(stream, status, code, &why);
        }
    }
    match crate::fleet::head_rows(
        &server.store,
        &server.rundir,
        &server.host,
        false,
        crate::fleet::ATTACH_TIMEOUT,
    ) {
        Ok(rows) => match rows.iter().find(|r| r.id == id) {
            Some(r) => reply::json(stream, 200, None, &json!({ "session": r.to_json() })),
            None => api_error(
                stream,
                502,
                "wake_failed",
                &format!("`{id}` was woken and `GET /v1/sessions` does not list it"),
            ),
        },
        Err(why) => api_error(stream, 500, "store_unreadable", &why),
    }
}

/// The `model` a wake asks for: an empty body wakes without one, and a body that is not one JSON
/// object with a non-empty string `model` is refused before anything is woken.
fn wake_model(body: &[u8]) -> Result<Option<String>, String> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(None);
    }
    let v = json_body(body)?;
    if !v.is_object() {
        return Err("the body must be a JSON object, e.g. {\"model\":\"glm/glm-5.4\"}".into());
    }
    match v.get("model") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(m)) if !m.trim().is_empty() => Ok(Some(m.trim().to_string())),
        Some(_) => Err("`model` is empty: name the model to wake on, or leave the key out".into()),
    }
}

/// How long a wake waits for the session to be live. A resume replays the conversation before the
/// daemon answers with the session, and a long one is a minute of work.
pub const WAKE_PATIENCE: Duration = Duration::from_secs(180);

/// How far a wake got. `Waking` is not a failure: the daemon is up and working through the resume,
/// and a caller that reports it as one is the defect this enum ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    Live,
    Waking,
}

/// Wake `session`, saying one line about how it went: the wake is the one thing a chat does that
/// starts a process, and a panel that says "did not wake" wants a log line that says what did.
fn wake_session(
    store: &Path,
    session: &str,
    worktree: &str,
    model: Option<&str>,
) -> Result<Wake, String> {
    let at = Instant::now();
    let woke = wake_now(store, session, worktree, model);
    // Whatever a listing read while this daemon was coming up is now wrong, and the caller reads
    // the same listing back in the same request.
    crate::fleet::briefs_cache_clear();
    let said = match &woke {
        Ok(Wake::Live) => format!(
            "woke `{session}` in {}s, its own daemon at {worktree}",
            at.elapsed().as_secs()
        ),
        Ok(Wake::Waking) => format!(
            "`{session}` is still being resumed after {}s ({worktree})",
            at.elapsed().as_secs()
        ),
        Err(why) => format!("waking `{session}` failed: {why}"),
    };
    eprintln!("head-api: {said}");
    woke
}

/// Wake `session` of `worktree`: the daemon first (one started on the id opens the session itself),
/// a resume when an up daemon holds none of it, then `/remote-control on` and the model when one was
/// asked for. The model, its endpoint and the dialect are the session row's own and the daemon
/// restores them at both open paths, and the point it stands at is the recorded one, so a wake that
/// names no model brings the session back exactly as it was. It returns `Live` once a head can
/// attach, `Waking` when the bound passed with the daemon still working, and `Err` only for a wake
/// that cannot come up at all.
fn wake_now(
    store: &Path,
    session: &str,
    worktree: &str,
    model: Option<&str>,
) -> Result<Wake, String> {
    let (d, session) = crate::tools::daemon_for_session(worktree, session, None)?;
    let live = || -> bool {
        crate::fleet::briefs(&d.socket, "", crate::fleet::ATTACH_TIMEOUT)
            .unwrap_or_default()
            .iter()
            .any(|b| b.live && b.session_id == session)
    };
    if !d.started && !live() {
        crate::head::resume_session_under(&d, &session, "")?;
    }
    let deadline = Instant::now() + WAKE_PATIENCE;
    while !live() {
        if Instant::now() >= deadline {
            return wake_bound_passed(crate::daemon::is_up(&d.socket), &session, &d.socket);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let h = crate::head::Head::attach(&d, &session)?;
    if let Some(m) = model {
        h.set_model(m, letibot_tools::builtins::task::ModelWhen::TurnEnd)?;
    }
    let s = crate::store::open(store, "session", None).map_err(|e| e.to_string())?;
    s.set_remote_control(&session, true)
        .map_err(|e| e.to_string())?;
    // A wake is a deliberate reopen, so the owner's own clock starts again here: a session somebody
    // brought back is not closed a minute later by a bound that kept running while its daemon was
    // down. An id with no owner row has nothing to reset, and that is not a failed wake.
    if let Err(why) = s.reopen_owner(&session, now_ms() as i64) {
        eprintln!("head-api: `{session}` is live but its TTL clock was not reset: {why}");
    }
    Ok(Wake::Live)
}

/// What a wake says when its bound passes. A daemon that answers is still working through the
/// resume: that is a wait and not a failure, so the wake route answers `202` and a chat tells the
/// person to send it again. A daemon that does not answer is a wake that is not coming, and that is
/// the failure.
fn wake_bound_passed(daemon_up: bool, session: &str, socket: &Path) -> Result<Wake, String> {
    if daemon_up {
        Ok(Wake::Waking)
    } else {
        Err(format!(
            "no daemon is answering on {} and `{session}` is not live: the resume did not finish",
            socket.display()
        ))
    }
}

/// The three points a chat has words for, in widening order. The harness names six points and a
/// chat picks between these three, which differ on one axis: what goes through without asking.
/// LibreChat has no other source for the catalogue, so the route carries it.
pub const CHAT_MODES: &[(&str, &str)] = &[
    (
        "default",
        "nothing goes through unasked: every write, command and call that leaves the box is posed \
         first",
    ),
    (
        "writes-allowed",
        "writes into the project go through; a command, and anything that leaves the box, still \
         asks",
    ),
    (
        "allow-all",
        "nothing asks, the always-ask list included: the boundary is the VM the session runs in, \
         or the operator's own word for this box",
    ),
];

/// `GET /v1/sessions/{model}/status`: one session as its chips read it - what is running, what
/// answers it, where it stands, how full its window is, the provider trouble still unresolved,
/// what its turn is doing right now (`progress`) and what its last finished turn cost it
/// (`last_turn`).
fn status_route(stream: &mut TcpStream, server: &Server, model: &str) {
    let row = match target(server, model) {
        Ok(row) => row,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let stored = store_row(server, &row.session_id);
    let (brief, snapshot) = match &row.socket {
        Some(socket) => match probe_session(socket, &row.session_id) {
            Ok(v) => v,
            Err(why) => return openai_error(stream, 502, &why),
        },
        None => (Vec::new(), None),
    };
    let brief = brief
        .iter()
        .find(|b| b.session_id == row.session_id && b.live);
    // The store holds it and exposes it and no daemon answers with it - including the race
    // where the session closed between the exposure check and this attach.
    let state = brief.map_or("stopped", crate::fleet::state_of);
    // The board questions relayed onto it, beside `state` which does not count them.
    let board_cards = brief.map_or(0, |b| crate::fleet::asks_of(b).1);
    let filed = snapshot
        .as_ref()
        .map(|s| s.warnings.as_slice())
        .unwrap_or(&[]);
    let turn_id = snapshot
        .as_ref()
        .and_then(|s| s.turn.as_ref())
        .map(|t| t.turn_id.clone());
    let mut body = json!({
        "state": state,
        "board_cards": board_cards,
        "llm": session_llm(brief, stored.as_ref()),
        "mode": mode_word(session_point(server, &row.session_id, &row.workspace)),
        "ctx": ctx_json(stored.as_ref()),
        "turn_id": turn_id.map(Value::from).unwrap_or(Value::Null),
        "notice": latest_notice(server, &row.session_id, filed).unwrap_or(Value::Null),
        "priority": priority_words(server, &row.session_id),
        // Additive: what the running turn is doing, for a chat's wait line. A session no daemon
        // holds has nothing running, whatever an old fold of it remembers.
        "progress": server.progress_json(&row.session_id, snapshot.as_ref(), state != "stopped"),
    });
    // Additive: the last finished turn's three figures, for a chat's header line. Absent - the
    // key, not a null - while there is no finished turn to read them from.
    if let Some(t) = last_turn_json(snapshot.as_ref()) {
        body["last_turn"] = t;
    }
    put_stale(&mut body, row.stale);
    reply::json(stream, 200, None, &body);
}

/// The two words a chip reads. `set` is the session's own `/priority` row; `effective` is the
/// word its next model request carries, which this server can only state when the setting is
/// explicit: under `auto` the daemon holds it, and it turns on who is looking at that moment.
fn priority_words(server: &Server, session: &str) -> Value {
    let set = crate::store::open_read(&server.store, "session", None)
        .ok()
        .and_then(|store| store.priority_set(session).ok().flatten())
        .unwrap_or_else(|| "auto".to_string());
    // The row holds the SETTING word (`background`); `batch` is taken for it as well, because that
    // is the word the wire carries and the daemon's own reading uses for the same class.
    let (set, effective) = match set.as_str() {
        "interactive" => ("interactive", Some("interactive")),
        "background" | "batch" => ("background", Some("batch")),
        _ => ("auto", None),
    };
    json!({ "set": set, "effective": effective })
}

/// `GET /v1/sessions/{model}/modes`: the catalogue a chat draws its picker from, and where this
/// session stands in it. The point is the store's - the session's own recorded point, or its
/// project's - which is the same order the daemon opens a session at.
fn modes_route(stream: &mut TcpStream, server: &Server, model: &str) {
    let row = match target(server, model) {
        Ok(row) => row,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let current = mode_word(session_point(server, &row.session_id, &row.workspace));
    let modes: Vec<Value> = CHAT_MODES
        .iter()
        .map(|(mode, about)| json!({ "mode": mode, "about": about }))
        .collect();
    reply::json(
        stream,
        200,
        None,
        &json!({ "modes": modes, "current": current }),
    );
}

/// `GET /v1/sessions/{model}/queue`: the prompts waiting for their turn on that session, in
/// the order they will run. The daemon owns the queue; this route reads it and steps aside.
/// A row whose turn has started is not in the list - the queue is what has not started.
fn queue_route(stream: &mut TcpStream, server: &Server, model: &str) {
    let row = match addressed(server, model) {
        Ok(r) => r,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let identity = format!("{IDENTITY_PREFIX}:queue");
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    if live.proto < QUEUE_READ_SINCE {
        live.detach();
        return api_error(
            stream,
            502,
            "daemon_too_old",
            "the daemon holding this session does not answer queue reads: it speaks a protocol \
             below 93; restart it to read the queue",
        );
    }
    if let Err(e) = live.client.list_queued_prompts() {
        live.detach();
        return openai_error(
            stream,
            502,
            &format!("could not ask the daemon for its queue: {e}"),
        );
    }
    let queued = match wait_frame(&mut live, QUEUE_PATIENCE, |f| {
        matches!(f, ServerFrame::QueuedPrompts { .. })
    }) {
        Waited::Frame(frame) => match *frame {
            ServerFrame::QueuedPrompts { queued, .. } => queued,
            other => {
                live.detach();
                return openai_error(
                    stream,
                    502,
                    &format!("the daemon answered {other:?}, not a queue"),
                );
            }
        },
        Waited::Byed(why) => {
            live.detach();
            return openai_error(stream, 502, &format!("the daemon closed the read: {why}"));
        }
        Waited::TimedOut => {
            live.detach();
            return openai_error(
                stream,
                502,
                &format!(
                    "the daemon did not answer the queue read within {QUEUE_PATIENCE:?}; the \
                     read was sent once and nothing was invented"
                ),
            );
        }
    };
    live.detach();
    let rows: Vec<Value> = queued
        .iter()
        .map(|q| {
            json!({
                "id": q.id,
                "text_preview": text_preview(&q.text),
                "ts": q.enqueued_ms,
            })
        })
        .collect();
    reply::json(stream, 200, None, &json!({ "queued": rows }));
}

/// `DELETE /v1/sessions/{model}/queue/{id}`: take one named row back before its turn. The
/// daemon answers in its own frame - the row came off, or it had already started - and this
/// route only translates: `200` with the id, `404` with the daemon's reason.
fn queue_withdraw_route(stream: &mut TcpStream, server: &Server, model: &str, id: &str) {
    let row = match addressed(server, model) {
        Ok(r) => r,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let identity = format!("{IDENTITY_PREFIX}:queue");
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    if live.proto < QUEUE_READ_SINCE {
        live.detach();
        return api_error(
            stream,
            502,
            "daemon_too_old",
            "the daemon holding this session does not read named take-backs: it speaks a \
             protocol below 93; restart it to empty the queue",
        );
    }
    let mine = match live.client.withdraw_prompt(0, id) {
        Ok(m) => m,
        Err(e) => {
            live.detach();
            return openai_error(
                stream,
                502,
                &format!("could not send the take-back of `{id}`: {e}"),
            );
        }
    };
    match wait_frame(&mut live, QUEUE_PATIENCE, |f| match f {
        ServerFrame::Accepted {
            client_request_id, ..
        } => *client_request_id == mine,
        ServerFrame::Rejected {
            client_request_id, ..
        } => *client_request_id == mine,
        _ => false,
    }) {
        Waited::Frame(frame) => match *frame {
            ServerFrame::Accepted { .. } => {
                live.detach();
                reply::json(stream, 200, None, &json!({ "withdrawn": id }));
            }
            ServerFrame::Rejected { reason, .. } => {
                live.detach();
                api_error(stream, 404, "not_queued", &reason);
            }
            other => {
                live.detach();
                openai_error(
                    stream,
                    502,
                    &format!("the daemon answered {other:?}, not a verdict on the take-back"),
                );
            }
        },
        Waited::Byed(why) => {
            live.detach();
            openai_error(
                stream,
                502,
                &format!("the daemon closed the take-back: {why}"),
            );
        }
        Waited::TimedOut => {
            live.detach();
            openai_error(
                stream,
                502,
                &format!(
                    "the daemon did not answer the take-back of `{id}` within \
                     {QUEUE_PATIENCE:?}; it was sent once and the row may still be queued"
                ),
            );
        }
    }
}

/// How a queue route's wait ended: the frame it asked for, the daemon's goodbye, or patience.
/// The frame is boxed: `ServerFrame` is far larger than the two other variants.
enum Waited {
    Frame(Box<ServerFrame>),
    Byed(String),
    TimedOut,
}

/// Wait for one frame the queue routes asked for, acking and skipping everything else: the
/// same bounded read `daemon_verb` keeps, with the wanted frame named instead of a verdict.
fn wait_frame(live: &mut Live, within: Duration, want: impl Fn(&ServerFrame) -> bool) -> Waited {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Waited::TimedOut;
        }
        match live.rx.recv_timeout(left.min(HEARTBEAT)) {
            Ok(Inbound::Frame(f)) => {
                if let ServerFrame::Event(env) = &f {
                    let _ = live.client.ack(Ack {
                        seq: env.seq,
                        rendered: 1,
                        filtered: 0,
                    });
                    continue;
                }
                if let ServerFrame::Bye { reason } = &f {
                    return Waited::Byed(reason.clone());
                }
                if want(&f) {
                    return Waited::Frame(Box::new(f));
                }
            }
            Ok(Inbound::Unreadable(_)) => continue,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Waited::Byed("the head's event feed stopped".into());
            }
        }
    }
}

/// The queue list's `text_preview`: the prompt on one line, at most 120 characters. Lines are
/// folded and runs of whitespace collapsed, and a long prompt is cut inside the bound and ends
/// in the ellipsis, so the field never runs past the width a chat reserves for one row.
fn text_preview(text: &str) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= 120 {
        return one;
    }
    let mut cut: String = one.chars().take(119).collect();
    cut.push('…');
    cut
}

/// The lane a chat message asked for: `"steer"` joins a running turn at its next step
/// boundary, `"queue"` waits for that turn's end, and `None` named no lane - see
/// [`lane_for`]. Anything else is refused by name rather than guessed at: the two lanes mean different
/// things and a typo is not a coin toss.
fn delivery_of(v: &Value) -> Result<Option<PromptDelivery>, String> {
    match v.get("delivery") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => match s.as_str() {
            "queue" => Ok(Some(PromptDelivery::Queue)),
            "steer" => Ok(Some(PromptDelivery::Steer)),
            other => Err(format!(
                "`delivery` is `{other}`: the lanes are `\"steer\"` and `\"queue\"`. Nothing was \
                 sent."
            )),
        },
        Some(_) => Err(
            "`delivery` is not a string: the lanes are `\"steer\"` and `\"queue\"`. Nothing was \
             sent."
                .to_string(),
        ),
    }
}

/// The lane a prompt travels on. One that named none waits behind a running turn, except while the
/// round has produced nothing: there it joins the request, as a line typed at a terminal does.
fn lane_for(asked: Option<PromptDelivery>, before_first_output: bool) -> PromptDelivery {
    asked.unwrap_or(if before_first_output {
        PromptDelivery::Steer
    } else {
        PromptDelivery::Queue
    })
}

/// The one-line fence a steered delivery is announced in: the chat draws where the prompt
/// went, and the turn id names the turn it joined. A client that does not know the tag sees
/// a fenced json block and ignores it, as it ignores the notice fences.
fn delivery_block(turn_id: &str) -> String {
    let body = letibot_wire::contract::Delivery {
        version: DELIVERY_FENCE_VERSION,
        delivery: "steer",
        turn_id: turn_id.to_string(),
    }
    .to_value();
    letibot_wire::fence::bare(DELIVERY_FENCE, &body.to_string())
}

/// Where `model` points: an exposed session and its socket, or - for one the store holds with
/// `/remote-control` on whose daemon no longer answers - its row and no socket. A model neither
/// answers to is the same 404 every other session route gives.
fn target(server: &Server, model: &str) -> Result<Target, (u16, String)> {
    match addressed(server, model) {
        Ok(row) => Ok(Target {
            stale: row.stale(),
            session_id: row.session_id,
            workspace: row.workspace,
            socket: Some(row.socket),
        }),
        // Not a live session. It may still be one the store holds and exposes, whose daemon no
        // longer answers with it: the status route says so instead of pretending it is gone.
        Err((404, why)) => match exposed_row_in_store(server, model) {
            Some(row) => Ok(Target {
                session_id: row.id,
                workspace: row.workspace_root,
                socket: None,
                stale: None,
            }),
            None => Err((404, why)),
        },
        Err(other) => Err(other),
    }
}

/// What a status route answers about: a session a daemon answers for (`socket`), or one the store
/// holds and exposes and no daemon does (`None`).
struct Target {
    session_id: String,
    workspace: String,
    socket: Option<PathBuf>,
    /// The daemon's protocol when it runs an older build.
    stale: Option<u32>,
}

/// The row of an exposed session the store holds and no daemon answers for, addressed the way
/// `names` addresses a live one. A session with `/remote-control` off is not here at all: the
/// route must not answer for a session no chat may read.
fn exposed_row_in_store(server: &Server, model: &str) -> Option<StoredSession> {
    let model = &decode_segment(model);
    if !crate::store::exists(&server.store) {
        return None;
    }
    let rows = crate::store::open_read(&server.store, "session", None)
        .ok()?
        .remote_control_sessions()
        .ok()?;
    // Addressed exactly as `/v1/models` spells a live one, so the same word reaches a session
    // whether or not its daemon is standing.
    let earlier = earlier_holder(server, model);
    let current = rows.iter().position(|s| {
        let title = s.title.clone().unwrap_or_default();
        let name = if title.trim().is_empty() {
            letibot_sessionlog::registry::short_id(&s.id)
        } else {
            title.trim().to_string()
        };
        names(
            model,
            &Exposed {
                session_id: s.id.clone(),
                model_id: format!("{name}@{}", server.host),
                title,
                workspace: s.workspace_root.clone(),
                socket: PathBuf::new(),
                created_ms: s.created_ms,
                daemon_protocol: 0,
            },
            &server.host,
        )
    });
    match current {
        Some(i) => rows.into_iter().nth(i),
        None => rows
            .into_iter()
            .find(|s| earlier.as_deref() == Some(s.id.as_str())),
    }
}

/// The session's own row, for the numbers only the store keeps: the window it plans its
/// compaction against and the last turn's prompt and cache counts.
fn store_row(server: &Server, session: &str) -> Option<StoredSession> {
    if !crate::store::exists(&server.store) {
        return None;
    }
    crate::store::open_read(&server.store, "session", None)
        .ok()?
        .session(session)
        .ok()?
}

/// `ctx` as the chips read it: the last turn's prompt tokens, the window that was measured
/// against, and what share of it the provider served from cache. Zeros are *not measured yet*,
/// which is a different fact from a full window and is drawn as one by the chip.
fn ctx_json(row: Option<&StoredSession>) -> Value {
    let (tokens, cached, window) = match row {
        Some(r) => (r.context_tokens, r.context_cached, r.context_window),
        None => (None, None, None),
    };
    let resident = tokens.unwrap_or(0);
    json!({
        "resident": resident,
        "window": window.unwrap_or(0),
        "cached_pct": match cached {
            Some(c) if resident > 0 => (c.saturating_mul(100) / resident).min(100),
            _ => 0,
        },
    })
}

/// `last_turn`: the three figures of the last finished turn - the ones the TUI header puts after
/// the model (`· 45 tok/s · 12.3s · 1k out`), read from the same `usage` and `timings` the
/// terminal reads, so a chat's header and the terminal's cannot disagree. Absent when there is no
/// finished turn - no daemon answers with the session, nothing has ended, or one is running - and
/// a key inside it is absent when that one figure was never measured. `duration_ms` is the round's
/// own wall clock: a status read has no turn clock of its own, and one round is the ordinary turn.
fn last_turn_json(snapshot: Option<&Snapshot>) -> Option<Value> {
    let figures = snapshot
        .and_then(|s| s.turn.as_ref())
        .and_then(|t| t.state.header_figures(None))?;
    let mut o = serde_json::Map::new();
    for (key, figure) in [
        ("tok_per_s", figures.tok_per_s.map(Value::from)),
        ("duration_ms", figures.duration_ms.map(Value::from)),
        ("out_tokens", figures.out_tokens.map(Value::from)),
    ] {
        if let Some(v) = figure {
            o.insert(key.to_string(), v);
        }
    }
    Some(Value::Object(o))
}

/// What answers this session: the model the last turn named, then what the daemon wired it to,
/// then the store's own choice - the order `GET /v1/sessions` spells `llm` in, read from
/// whichever of the two was reachable. Empty is *not known*, and not a guess.
fn session_llm(brief: Option<&SessionBrief>, row: Option<&StoredSession>) -> String {
    for name in [
        brief.map(|b| b.status.model.as_str()),
        brief.map(|b| b.wiring.model.as_str()),
        row.and_then(|r| r.provider_choice.as_deref()),
        row.map(|r| r.model_id.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        if !name.trim().is_empty() {
            return letibot_sessionlog::protocol::model_word(name).to_string();
        }
    }
    String::new()
}

/// The point this session stands at: its own recorded one, or its project's, which is what the
/// daemon opened it at when nobody moved it.
fn session_point(server: &Server, session: &str, workspace: &str) -> letibot_tools::mode::Mode {
    let modes = letibot_harnessd::modes::ModeStore::load(&server.store);
    modes
        .session(session)
        .map(|(m, _)| m)
        .unwrap_or_else(|| modes.for_project(Path::new(workspace)))
}

/// The wire word for a harness point. The six named points collapse onto these three by what they
/// let through unasked: `automode` asks for every write, so it is `default`, and
/// `automode-edits` admits writes, so it is `writes-allowed`.
fn mode_word(point: letibot_tools::mode::Mode) -> &'static str {
    if point.admits_everything() {
        "allow-all"
    } else if point.write == letibot_tools::mode::Disposition::Admit {
        "writes-allowed"
    } else {
        "default"
    }
}

/// The notice a chip shows: the newest line still standing for this session, and `null` when
/// nothing does. `since_ms` is how long it has been standing. A server that has seen the session's
/// events holds the feed itself; one that has not replays the snapshot's warnings, as a head that
/// attached mid-episode does.
fn latest_notice(
    server: &Server,
    session: &str,
    filed: &[letibot_sessionlog::view::Warned],
) -> Option<Value> {
    let held = server
        .notices
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session)
        .cloned();
    let feed = held.unwrap_or_else(|| notices::feed_from_warnings(filed));
    let newest = feed.newest()?;
    Some(notices::standing(newest).body(
        notices::age_ms(newest.at_ms, letibot_sessionlog::registry::now_ms()),
        &notices::notice_id(&newest.code, newest.at_ms),
        session,
    ))
}

/// One bounded attach for the status route: the daemon's briefs and this session's snapshot, from
/// a head that detaches at once. Bounded like [`crate::fleet::briefs`], for the daemon that
/// accepts a connection and never answers.
fn probe_session(
    socket: &Path,
    session: &str,
) -> Result<(Vec<SessionBrief>, Option<Snapshot>), String> {
    let (tx, rx) = mpsc::channel();
    let (socket, session) = (socket.to_path_buf(), session.to_string());
    std::thread::Builder::new()
        .name("head-api-status".into())
        .spawn(move || {
            let _ = tx.send(probe_once(socket, session));
        })
        .map_err(|e| format!("no thread to ask with: {e}"))?;
    rx.recv_timeout(crate::fleet::ATTACH_TIMEOUT)
        .unwrap_or_else(|_| Err("the daemon did not answer the status probe".into()))
}

fn probe_once(
    socket: PathBuf,
    session: String,
) -> Result<(Vec<SessionBrief>, Option<Snapshot>), String> {
    let caps = Caps {
        row_bodies: true,
        ..Caps::default()
    };
    let (mut client, hello, reader) = HeadClient::attach(
        &socket,
        &session,
        0,
        HEAD_KIND,
        &format!("{IDENTITY_PREFIX}:status"),
        caps,
    )
    .map_err(|e| format!("could not attach to {session}: {e}"))?;
    let _ = client.detach();
    drop(reader);
    match hello {
        ServerFrame::Hello {
            sessions, snapshot, ..
        } => Ok((sessions, snapshot.map(|s| *s))),
        other => Err(format!("expected a Hello, got {other:?}")),
    }
}

/// `POST /v1/sessions {"folder","host","model"?,"mode"?,"prompt"?}` - open a NEW session
/// for the chat through the chain `leticode_start` runs, on a host `GET /v1/hosts` lists. The
/// folder is one `GET /v1/folders` lists, a registered project's, or any other the box says is a
/// directory. `{"project", "host"?}` in place of `folder` starts in the project's folder on that
/// box, its first candidate when no host is named, with the project's model and mode unless the
/// body names them. The answer is the row `GET /v1/sessions` spells for it, live.
///
/// `{"package","brief"}` opens it in a worktree of its own on `pk/<id>/<package>`, cut from the
/// folder's repository; the row then also says `package`, `worktree`, `branch` and the base.
fn sessions_start_route(stream: &mut TcpStream, server: &Server, label: &str, body: &[u8]) {
    let mut want = match start_want(body) {
        Ok(w) => w,
        Err((code, why)) => return api_error(stream, 400, code, &why),
    };
    let projector = projects::Projector::of_server(server);
    let mode_asked = want.mode.is_some();
    if let Some(name) = want.project.clone()
        && let Err((code, why)) = want.resolve_project(&projector, &server.host, &name)
    {
        return api_error(stream, 400, code, &why);
    }
    // This box's own name is `local`: a chat names the machine it runs on, not a placement.
    let own_box = folder_check::is_here(&want.host, &server.host, projector.here());
    if !own_box && !host_names().contains(&want.host) {
        return api_error(
            stream,
            400,
            "unknown_host",
            &format!(
                "`{}` is not a host `GET /v1/hosts` lists: name one of that list (`local` is this \
                 box)",
                want.host
            ),
        );
    }
    let box_ = match own_box {
        true => projector.here().to_string(),
        false => want.host.clone(),
    };
    // What a chat may pick from is what it may name here; anything else is asked of the box.
    let folders = match crate::fleet::recent_folders(&server.store) {
        Ok(f) => f,
        Err(why) => return api_error(stream, 500, "store_unreadable", &why),
    };
    if want.project.is_none()
        && !folders.contains(&want.folder)
        && !projector.names_folder(&box_, &want.folder)
    {
        match folder_check::check(server, projector.here(), &want.host, &want.folder) {
            Ok(c) if c.dir => want.folder = c.path.unwrap_or(want.folder),
            Ok(c) => {
                return api_error(
                    stream,
                    400,
                    "unknown_folder",
                    &folder_check::missing(&want.folder, &c),
                );
            }
            Err(e) => return e.refuse(stream),
        }
    }
    if want.package.is_some()
        && let Err((code, why)) = want.settle_package(&projector, &box_, mode_asked)
    {
        return api_error(stream, 400, code, &why);
    }
    let mode = want
        .mode
        .clone()
        .unwrap_or_else(|| crate::tools::DEFAULT_MODE.to_string());
    // `local` is this box, which is a start's `vm: false` and no host.
    let (host, vm) = match own_box {
        true => (None, Some(false)),
        false => (Some(want.host.as_str()), None),
    };
    let identity = head_identity(label);
    let started = match crate::tools::start_from_chat(
        &want.folder,
        want.model.as_deref(),
        &mode,
        host,
        vm,
        want.prompt.as_deref(),
        want.max_turns,
        &identity,
        want.package
            .as_deref()
            .map(|name| (name, server.store.as_path())),
        want.takeover,
    ) {
        Ok(started) => started,
        Err(why) => {
            // A folder a package session holds is a conflict the caller can settle - stop it, or
            // ask for the takeover - not a daemon that failed.
            let (status, code) = if why.starts_with(crate::tools::REJECT_WORKTREE_HELD) {
                (409, "worktree_held")
            } else {
                (502, "start_failed")
            };
            return api_error(stream, status, code, &why);
        }
    };
    let id = started["session"].as_str().unwrap_or_default();
    match started_row(server, id, &identity) {
        Ok(mut row) => {
            if let Some(name) = &want.package {
                row["package"] = json!(name);
                for key in ["worktree", "branch", "base_sha", "base_from"] {
                    row[key] = started[key].clone();
                }
            }
            reply::json(stream, 201, None, &row)
        }
        Err(why) => api_error(stream, 502, "start_failed", &why),
    }
}

/// What a start asks for: a folder (or a project) and a host by the lists' own spellings, the
/// point when one is named, and no prompt when the one given is blank.
struct StartWant {
    folder: String,
    host: String,
    project: Option<String>,
    model: Option<String>,
    mode: Option<String>,
    prompt: Option<String>,
    /// The Claude Code turn cap, given only with that engine.
    max_turns: Option<u32>,
    /// The package's name as its directory and branch spell it.
    package: Option<String>,
    /// Take the folder from the package session live in it, stopping that session first. Without
    /// it, a start into a folder a package session holds is refused and the refusal names it.
    takeover: bool,
}

impl StartWant {
    /// The row's model and mode, where the body names none.
    fn take_defaults(&mut self, def: &projects::Def) {
        if self.model.is_none() {
            self.model = def.model.clone();
        }
        if self.mode.is_none() {
            self.mode = def.mode.clone();
        }
    }

    /// A package start's folder and defaults, before anything is made: the folder is in a
    /// repository on this box, where its worktree is cut, and `allow-all` is the body's own word.
    fn settle_package(
        &mut self,
        projector: &projects::Projector,
        box_: &str,
        mode_asked: bool,
    ) -> Result<(), (&'static str, String)> {
        if letibot_tools::git::repo_of_worktree(Path::new(&self.folder)).is_none() {
            return Err((
                "not_a_repository",
                format!(
                    "`{}` is not in a git repository on this box, and a package is a worktree and \
                     a branch of one: nothing was started. Name a folder in a repository, or \
                     leave `package` out to start in the folder itself",
                    self.folder
                ),
            ));
        }
        if let Some(def) = projector.row_of_folder(box_, &self.folder) {
            self.take_defaults(def);
        }
        let widest = self
            .mode
            .as_deref()
            .and_then(|m| letibot_tools::mode::Mode::parse(m).ok())
            .is_some_and(|m| m.admits_everything());
        if widest && !mode_asked {
            return Err((
                "mode_not_asked",
                "the project's row says `allow-all`, which a package takes only when the start \
                 asks for it: nothing was started. Send `mode` with the point you want"
                    .into(),
            ));
        }
        Ok(())
    }

    /// A project start's folder, host and defaults, from the registry row: the named box's folder,
    /// or the first candidate's when no host was named.
    fn resolve_project(
        &mut self,
        projector: &projects::Projector,
        server_host: &str,
        name: &str,
    ) -> Result<(), (&'static str, String)> {
        let Some(def) = projector.defs.iter().find(|d| d.name == name) else {
            return Err((
                "unknown_project",
                format!("`{name}` is not a registered project: `GET /v1/projects` lists them"),
            ));
        };
        let wanted = match self.host.as_str() {
            "" => def
                .folders
                .first()
                .map(|f| f.box_.clone())
                .unwrap_or_default(),
            h if folder_check::is_here(h, server_host, projector.here()) => {
                projector.here().to_string()
            }
            h => h.to_string(),
        };
        let Some(f) = def.folders.iter().find(|f| f.box_ == wanted) else {
            let mut boxes: Vec<&str> = def.folders.iter().map(|f| f.box_.as_str()).collect();
            boxes.dedup();
            return Err((
                "no_folder_on_host",
                format!(
                    "project `{name}` has no folder on `{wanted}`: it has one on {}",
                    boxes.join(", ")
                ),
            ));
        };
        self.folder = f.abs.clone();
        self.host = wanted;
        self.take_defaults(def);
        Ok(())
    }
}

/// The body of a start, or the 400's code and sentence: a body that is not one JSON object, a
/// folder or host that is missing or not a string, and an optional field that is not a string.
/// A `project` stands in for `folder` and makes `host` optional, and so does a `package`, which is
/// cut on this box and needs a `brief`.
fn start_want(body: &[u8]) -> Result<StartWant, (&'static str, String)> {
    let v = json_body(body).map_err(|why| ("invalid_request", why))?;
    if !v.is_object() {
        return Err((
            "invalid_request",
            "the body must be a JSON object, e.g. {\"folder\":\"/work/repo\",\"host\":\"local\"}"
                .into(),
        ));
    }
    let named = |key: &str, code: &'static str, list: &str| match v.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        _ => Err((
            code,
            format!("`{key}` is required: one of the names `{list}` lists"),
        )),
    };
    let optional = |key: &str| match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(("invalid_request", format!("`{key}` must be a string"))),
    };
    let package = match optional("package")? {
        Some(name) => {
            Some(letibot_tools::lifecycle::package_dir(&name).map_err(|e| ("invalid_request", e))?)
        }
        None => None,
    };
    let project = optional("project")?
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    let (folder, host) = match &project {
        Some(_) if v.get("folder").is_some_and(|f| !f.is_null()) => {
            return Err((
                "invalid_request",
                "name `project` or `folder`, not both".into(),
            ));
        }
        Some(_) => (
            String::new(),
            optional("host")?
                .map(|h| h.trim().to_string())
                .unwrap_or_default(),
        ),
        None => (
            named("folder", "unknown_folder", "GET /v1/folders")?,
            match package.is_some() && v.get("host").is_none_or(Value::is_null) {
                true => "local".to_string(),
                false => named("host", "unknown_host", "GET /v1/hosts")?,
            },
        ),
    };
    let model = claude_model(
        optional("model")?.filter(|m| !m.trim().is_empty()),
        optional("engine")?,
        optional("claude_session")?,
    )?;
    let on_claude = model
        .as_deref()
        .is_some_and(letibot_harnessd::claude_engine::Choice::names);
    let max_turns = match v.get("max_turns") {
        None | Some(Value::Null) => None,
        Some(n) => match n.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) if n > 0 && on_claude => Some(n),
            Some(n) if n > 0 => {
                return Err((
                    "invalid_request",
                    "`max_turns` caps Claude Code's turns: send it with `\"engine\":\"claude\"`"
                        .into(),
                ));
            }
            _ => {
                return Err((
                    "invalid_request",
                    "`max_turns` must be a whole number of turns, at least 1".into(),
                ));
            }
        },
    };
    let mode = optional("mode")?.filter(|m| !m.trim().is_empty());
    let takeover = match v.get("takeover") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(("invalid_request", "`takeover` must be a boolean".into())),
    };
    let prompt = optional("prompt")?.filter(|p| !p.trim().is_empty());
    let brief = optional("brief")?.filter(|b| !b.trim().is_empty());
    let prompt = match (&package, prompt, brief) {
        (None, prompt, None) => prompt,
        (None, _, Some(_)) => {
            return Err((
                "invalid_request",
                "`brief` is a package's first prompt: send it with `package`, or send `prompt`"
                    .into(),
            ));
        }
        (Some(_), None, Some(brief)) => Some(brief),
        (Some(_), _, _) => {
            return Err((
                "invalid_request",
                "a `package` start takes its first prompt as `brief`, which is required, and no \
                 `prompt`"
                    .into(),
            ));
        }
    };
    Ok(StartWant {
        folder,
        host,
        project,
        model,
        mode,
        prompt,
        max_turns,
        package,
        takeover,
    })
}

/// A start's model when its engine is Claude Code: `{"engine":"claude"}` is the `claude` model,
/// `claude_session` resumes that Claude Code session under its own id, and a `model` beside it is
/// Claude Code's own `--model`. Any other engine word is refused rather than ignored.
fn claude_model(
    model: Option<String>,
    engine: Option<String>,
    session: Option<String>,
) -> Result<Option<String>, (&'static str, String)> {
    let engine = engine
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty());
    match engine.as_deref() {
        None | Some("letibot") if session.is_none() => return Ok(model),
        None | Some("letibot") => {
            return Err((
                "invalid_request",
                "`claude_session` is a Claude Code session: send it with `\"engine\":\"claude\"`"
                    .into(),
            ));
        }
        Some("claude") => {}
        Some(other) => {
            return Err((
                "unknown_engine",
                format!("`engine` is `letibot` or `claude`, not `{other}`"),
            ));
        }
    }
    let mut word = match model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => match m.split_once(['/', ':']) {
            // A chat may spell the model the daemon's `/models` does: `claude:opus5.5`, `claude/opus`.
            Some(("claude", _)) => m.to_string(),
            _ => format!("claude/{m}"),
        },
        None => "claude".to_string(),
    };
    if let Some(id) = session.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !letibot_claude::is_session_id(id) || id.len() != 36 {
            return Err((
                "invalid_request",
                format!("`claude_session` is a Claude Code session uuid, not `{id}`"),
            ));
        }
        word.push('#');
        word.push_str(&id.to_ascii_lowercase());
    }
    // A model Claude Code has not is refused here, by name, before a session is opened for it.
    if let Some(why) = letibot_harnessd::claude_engine::Choice::refusal(&word) {
        return Err(("unknown_model", why));
    }
    Ok(Some(word))
}

#[cfg(test)]
mod package_start_tests {
    use super::*;

    /// A project's row fills only what the body left out.
    #[test]
    fn a_rows_model_and_mode_stand_behind_the_bodys() {
        let defs = projects::parse(
            "[project.demo]\nfolders = { b = \"/w/demo\" }\nmodel = \"glm\"\nmode = \"read-only\"\n",
            "/home/x",
        )
        .unwrap();
        let taken = |body: Value| {
            let mut want = start_want(body.to_string().as_bytes()).unwrap();
            want.take_defaults(&defs[0]);
            (want.model, want.mode, want.host)
        };
        let s = |v: &str| Some(v.to_string());
        assert_eq!(
            taken(json!({ "package": "p", "folder": "/w/demo", "brief": "go" })),
            (s("glm"), s("read-only"), "local".to_string())
        );
        assert_eq!(
            taken(json!({
                "package": "p", "folder": "/w/demo", "host": "b", "brief": "go",
                "model": "deepseek", "mode": "allow-all",
            })),
            (s("deepseek"), s("allow-all"), "b".to_string())
        );
    }
}

#[cfg(test)]
mod claude_start_tests {
    use super::*;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    /// A chat starts Claude Code by engine, with its own model, or resumes a session by its id.
    #[test]
    fn an_engine_word_becomes_the_claude_model() {
        assert_eq!(claude_model(s("deepseek"), None, None), Ok(s("deepseek")));
        assert_eq!(claude_model(None, s("claude"), None), Ok(s("claude")));
        assert_eq!(
            claude_model(s("opus"), s("claude"), None),
            Ok(s("claude/opus"))
        );
        assert_eq!(
            claude_model(None, s("claude"), s("053AD213-08E0-49AE-9DBA-CC3FE46A282F")),
            Ok(s("claude#053ad213-08e0-49ae-9dba-cc3fe46a282f"))
        );
        assert_eq!(
            claude_model(None, s("claude"), s("../x")).unwrap_err().0,
            "invalid_request"
        );
        assert_eq!(
            claude_model(None, None, s("053ad213-08e0-49ae-9dba-cc3fe46a282f"))
                .unwrap_err()
                .0,
            "invalid_request"
        );
        assert_eq!(
            claude_model(None, s("gpt"), None).unwrap_err().0,
            "unknown_engine"
        );
        // The daemon's own spellings: the colon form, a friendly name, and a refusal by name.
        assert_eq!(
            claude_model(s("claude:opus5.5"), s("claude"), None),
            Ok(s("claude:opus5.5"))
        );
        let (code, why) = claude_model(s("gpt5"), s("claude"), None).unwrap_err();
        assert_eq!(code, "unknown_model");
        assert!(
            why.contains("`gpt5`") && why.contains("`claude/opus5.5`"),
            "{why}"
        );
        let want = start_want(
            br#"{"folder":"/work/project","host":"local","engine":"claude","claude_session":"053ad213-08e0-49ae-9dba-cc3fe46a282f"}"#,
        )
        .ok()
        .unwrap();
        assert_eq!(
            want.model.as_deref(),
            Some("claude#053ad213-08e0-49ae-9dba-cc3fe46a282f")
        );
        assert_eq!(want.max_turns, None);
        let start = |rest: &str| {
            start_want(format!(r#"{{"folder":"/w","host":"local",{rest}}}"#).as_bytes())
                .map(|w| w.max_turns)
                .map_err(|(code, _)| code)
        };
        assert_eq!(start(r#""engine":"claude","max_turns":40"#), Ok(Some(40)));
        for bad in [
            r#""max_turns":40"#,
            r#""engine":"claude","max_turns":0"#,
            r#""engine":"claude","max_turns":"40""#,
        ] {
            assert_eq!(start(bad), Err("invalid_request"), "{bad}");
        }
    }
}

/// How long a start waits for the session's row and for its daemon to hold it live.
const START_PATIENCE: Duration = Duration::from_secs(30);

/// The row `GET /v1/sessions` spells for the session a start opened, once its daemon holds it
/// live - with `/remote-control` on for it and the chat that asked recorded as its starter.
fn started_row(server: &Server, id: &str, identity: &str) -> Result<Value, String> {
    let store = crate::store::open(&server.store, "session", None).map_err(|why| {
        format!("`{id}` was started and the store could not be opened to expose it: {why}")
    })?;
    // The row is the daemon worker's to write, a moment after the id is the registry's.
    let deadline = Instant::now() + START_PATIENCE;
    loop {
        match store.set_remote_control(id, true) {
            Ok(()) => break,
            Err(StoreError::NotFound(_)) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(why) => {
                return Err(format!(
                    "`{id}` was started and could not be exposed to chat: {why}"
                ));
            }
        }
    }
    // Who opened it is a record on the row, not a condition of the session's being usable.
    if let Err(why) = crate::tools::record_starter_in(&store, id, identity, Duration::from_secs(5))
    {
        eprintln!("head-api: `{id}` is not recorded as `{identity}`'s: {why}");
    }
    let deadline = Instant::now() + START_PATIENCE;
    loop {
        let live = crate::fleet::head_rows(
            &server.store,
            &server.rundir,
            &server.host,
            false,
            crate::fleet::ATTACH_TIMEOUT,
        )
        .map_err(|why| {
            format!("`{id}` was started and `GET /v1/sessions` could not read it: {why}")
        })?
        .into_iter()
        .find(|r| r.id == id)
        .filter(|r| r.live);
        if let Some(row) = live {
            return Ok(session_json(&row, &projects::Projector::of_server(server)));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "`{id}` was started and its daemon does not hold it live within {START_PATIENCE:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `local`, then every `hosts.toml` name: what `GET /v1/hosts` lists and a start may name.
fn host_names() -> Vec<String> {
    let mut names = vec!["local".to_string()];
    names.extend(letibot_tools::remote::Hosts::load().names());
    names
}

fn hosts_route(stream: &mut TcpStream) {
    reply::json(stream, 200, None, &json!({ "hosts": host_names() }));
}

fn folders_route(stream: &mut TcpStream, server: &Server) {
    match crate::fleet::recent_folders(&server.store) {
        Ok(folders) => {
            reply::json(stream, 200, None, &json!({ "folders": folders }));
        }
        Err(why) => api_error(stream, 500, "store_unreadable", &why),
    }
}

/// One verb as `GET /v1/sessions/{model}/verbs` lists it: its name, its arguments as a head types
/// them, and one line on what it does.
struct VerbDoc {
    verb: &'static str,
    args: &'static str,
    about: &'static str,
}

/// The verbs a chat may run, in the order the list answers: head-api's own first, then the
/// daemon's. Every name is on [`CHAT_HEAD_VERBS`] or [`CHAT_VERBS`] and nothing else is (pinned
/// below, both ways).
const VERB_DOCS: &[VerbDoc] = &[
    VerbDoc {
        verb: "compact",
        args: "",
        about: "one summary turn over the history replaces it; the summary streams on the session's \
                 own log",
    },
    VerbDoc {
        verb: "rename",
        args: "TITLE",
        about: "the session's title, as a picker's `/rename`",
    },
    VerbDoc {
        verb: "archive",
        args: "",
        about: "the session out of sight, as a picker's `/archive`",
    },
    VerbDoc {
        verb: "close",
        args: "",
        about: "the session's holds released, as a picker's `/close`",
    },
    VerbDoc {
        verb: "retry",
        args: "",
        about: "the failed turn's last request again, as it was",
    },
    VerbDoc {
        verb: "models",
        args: "[NAME [turn-end|next-round|on-compaction|now]]",
        about: "the models this box holds; with a name, this session moves to it",
    },
    VerbDoc {
        verb: "effort",
        args: "[off|low|medium|high|max]",
        about: "this session's reasoning effort; bare reports it",
    },
    VerbDoc {
        verb: "auto-compact",
        args: "[on|status]",
        about: "the compaction wall's controller; bare reports it",
    },
    VerbDoc {
        verb: "clear",
        args: "[what to do next]",
        about: "a fresh conversation for the same session: the board, jobs and settings carry on, \
                 the history does not",
    },
    VerbDoc {
        verb: "fork",
        args: "[N|ROW]",
        about: "a new session that is this conversation up to message N; bare lists the messages",
    },
    VerbDoc {
        verb: "note",
        args: "accept [N] | decline [N]",
        about: "the operator's answer to the shadow's note on a turn",
    },
    VerbDoc {
        verb: "permissions",
        args: "[revoke ID]",
        about: "the grants kept for this session and its review queue",
    },
    VerbDoc {
        verb: "subagents",
        args: "[N|default]",
        about: "how many subagents this session's tree runs at once; bare reports it",
    },
    VerbDoc {
        verb: "tools",
        args: "",
        about: "what this conversation can call, and what it only looks like it can",
    },
    VerbDoc {
        verb: "queue",
        args: "/PATH VERB …",
        about: "the merge queue of the repository at PATH; bare is this project's",
    },
    VerbDoc {
        verb: "remote-control",
        args: "[on|off|status]",
        about: "whether this session is exposed to the head API; bare toggles it",
    },
    VerbDoc {
        verb: "priority",
        args: "[interactive|background|auto]",
        about: "which of the box's server queues this session's model requests claim; bare says \
                 what the next one claims and why",
    },
];

/// What `/compact` is told: the daemon answers it with a summary turn, never a slash reply.
const COMPACT_ASKED: &str = "compacting this conversation: one summary turn over the history replaces \
     it, and the summary streams on the session's own log";

/// `PATH_SESSIONS/<model>/<tail>` for the two verb routes: the model id and the tail. Any other
/// path under `/v1/sessions/` is `None`, and falls through to the 404.
fn session_verb_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(PATH_SESSIONS)?.strip_prefix('/')?;
    let (model, tail) = rest.rsplit_once('/')?;
    matches!(tail, SESSION_VERBS_TAIL | SESSION_VERB_TAIL).then_some((model, tail))
}

/// `PATH_SESSIONS/<model>/<tail>` for the session routes behind the owner gate: the model id and
/// the tail. A model id is one segment, so a deeper path is no route here either.
fn session_action_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(PATH_SESSIONS)?.strip_prefix('/')?;
    let (model, tail) = rest.rsplit_once('/')?;
    if model.is_empty() || model.contains('/') {
        return None;
    }
    matches!(
        tail,
        SESSION_STATUS_TAIL
            | SESSION_MODES_TAIL
            | SESSION_QUEUE_TAIL
            | SESSION_HISTORY_TAIL
            | SESSION_MODELS_TAIL
            | SESSION_MODEL_TAIL
            | SESSION_MODE_TAIL
            | SESSION_VISIBILITY_TAIL
            | SESSION_SELECTION_TAIL
    )
    .then_some((model, tail))
}

/// `PATH_SESSIONS/<model>/queue/<row id>`: the model id and the queued row's id, for the named
/// take-back. A model id is one segment and so is a row id, so any other depth is no route -
/// including `/v1/sessions/queue/h1-1`, which has no model to ask.
fn session_queue_id_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(PATH_SESSIONS)?.strip_prefix('/')?;
    let (model_and_tail, id) = rest.rsplit_once('/')?;
    if id.is_empty() {
        return None;
    }
    let (model, tail) = model_and_tail.rsplit_once('/')?;
    (tail == SESSION_QUEUE_TAIL && !model.is_empty() && !model.contains('/')).then_some((model, id))
}

/// The session a verb route is addressed by, or the status and sentence the other routes answer
/// for a model that is not exposed.
fn addressed(server: &Server, model: &str) -> Result<Exposed, (u16, String)> {
    match resolve_exposed(server, model) {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err((404, no_session_said(model))),
        Err(why) => Err((500, why)),
    }
}

/// `GET /v1/sessions/{model}/verbs`: what a chat may run on that session. The model is only
/// checked to exist; the list is every session's.
fn verbs_route(stream: &mut TcpStream, server: &Server, model: &str) {
    if let Err((status, why)) = addressed(server, model) {
        return openai_error(stream, status, &why);
    }
    let verbs: Vec<Value> = VERB_DOCS
        .iter()
        .map(|d| json!({ "verb": d.verb, "args": d.args, "about": d.about }))
        .collect();
    reply::json(stream, 200, None, &json!({ "verbs": verbs }));
}

// --------------------------------------------------------------- history

/// The tool a question card comes from. Its own result row is the answer the card settled with,
/// not a message, and the card below renders it.
const ASK_USER_QUESTION: &str = "ask_user_question";
/// What the question row's text starts with — see `letibot_harnessd::harness::trail::question_row_text`.
const ASKED_PREFIX: &str = "asked: ";
/// The line the offered options follow, in that same row.
const ASKED_OPTIONS_MARK: &str = "\noptions offered:";
/// How far above a page the read looks for the prompt that opened the turn the page's first row
/// belongs to. An operator prompt is the only row in the store that names a turn, so a turn longer
/// than this has no id on the rows above the scan.
const HISTORY_TURN_SCAN: u32 = 512;

/// How many rows past a page are read: the answer to a question that is its last row, and the call
/// that took up an offer near its end.
const HISTORY_AFTER: u32 = 32;

/// `GET /v1/sessions/{model}/history`: the page of an existing conversation a chat replays into its
/// own transcript, so opening a session that has already talked does not open an empty one.
fn history_route(stream: &mut TcpStream, server: &Server, model: &str, path_and_query: &str) {
    let row = match addressed(server, model) {
        Ok(row) => row,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    match history_page(server, &row, path_and_query) {
        Ok(page) => reply::json(stream, 200, None, &page),
        Err((status, code, why)) => api_error(stream, status, code, &why),
    }
}

/// One page of a session's history: the newest `limit` rows before `before`, newest page first with
/// the rows of a page oldest first. Paging walks the **current** transcript, not the chain of them a
/// compaction leaves behind: a compaction writes its summary and the tail it replaced into the new
/// transcript, so the chain would replay the same rows twice. The rows a compaction replaced are
/// what the live stream never showed either.
///
/// The ordinals a page speaks are the SESSION's, not the transcript's: `total`, `before` and every
/// item's `seq` carry the rows the current transcript replaced. A chat holds a page's `seq` as the
/// cursor it reads on from for days, and a transcript's own numbering restarts at 0 at every fork,
/// which leaves such a cursor above every row written after it - the chat then reads nothing, ever.
fn history_page(
    server: &Server,
    row: &Exposed,
    path_and_query: &str,
) -> Result<Value, (u16, &'static str, String)> {
    let limit = match query_param(path_and_query, "limit") {
        None => HISTORY_LIMIT_DEFAULT,
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|_| bad_request(format!("`limit` is a row count, not `{raw}`")))?,
    };
    if limit == 0 {
        return Err(bad_request("`limit` is at least one row"));
    }
    let limit = limit.min(HISTORY_LIMIT_MAX);
    let before = match query_param(path_and_query, "before") {
        None => None,
        Some(raw) => Some(
            raw.parse::<u32>()
                .map_err(|_| bad_request(format!("`before` is a row number, not `{raw}`")))?,
        ),
    };
    // The rows live in the project's own store, so this reads it the way the bridge's other readers
    // do: read-only, and never creating a store that is not there.
    let workspace = Path::new(&row.workspace);
    let store = crate::store::open_read(&server.store, "transcript", Some(workspace))
        .map_err(store_error)?;
    let (transcript, base) = match store
        .current_transcript_mark(&row.session_id)
        .map_err(store_error)?
    {
        // A session whose daemon never wrote a row: an empty history, not a missing one.
        None => return Ok(json!({"items": [], "before": Value::Null, "total": 0})),
        Some(mark) => mark,
    };
    let here = store.item_count(&transcript).map_err(store_error)?;
    let total = base.saturating_add(here);
    // `before` is said in the ordinals this page hands out; the window the store reads is the
    // transcript's own. A cursor from a transcript this one replaced is below its base, and lands
    // on the oldest page rather than somewhere in the middle of the conversation.
    let end = before
        .map(|before| before.saturating_sub(base))
        .unwrap_or(here)
        .min(here);
    let start = end.saturating_sub(limit);
    // The turn the page's first row belongs to may have opened above the window, and an operator
    // prompt is the only row that names it, so the rows just above are read for that - and one
    // further still, because the answer row of a question is not a prompt and the row before it
    // is what says so.
    let scan = if start == 0 {
        0
    } else {
        HISTORY_TURN_SCAN.min(start - 1) + 1
    };
    let rows = store
        .rows_json_from(
            &transcript,
            start - scan,
            (end - (start - scan)) + (here - end).min(HISTORY_AFTER),
        )
        .map_err(store_error)?;
    Ok(json!({
        "items": history_items(&transcript, base, &rows, scan as usize, (end - start) as usize),
        // Ask with this cursor for the next, older page; null once the oldest row is out.
        "before": if start > 0 {
            json!(base.saturating_add(start))
        } else {
            Value::Null
        },
        "total": total,
    }))
}

/// Which item a stored row becomes, or `None` when the row is the daemon's machinery rather than the
/// conversation. This is the whole of what a replay shows: a kind this build does not name here has
/// no item, so nothing a newer daemon records — a secret request, a board offer — reaches a chat
/// through it. A secret ask in particular has no item at all: its answer goes to a person and the
/// daemon strips it from what the model sees.
pub fn history_role(kind: &str, row: &Value) -> Option<&'static str> {
    match kind {
        "user" => {
            if row["speaker"].as_str() == Some("operator") {
                Some("user")
            } else if row_text(row).starts_with(ASKED_PREFIX) {
                // The question row is the card, not a message from a person: `ask_user_question`
                // writes it, with the answer row next to it, when the question settles.
                Some("card")
            } else {
                // Another agent's message, relayed by the daemon.
                Some("notice")
            }
        }
        // A row that carries only tool calls says nothing the tool rows below it do not.
        "assistant" => {
            if row_text(row).is_empty() {
                None
            } else {
                Some("assistant")
            }
        }
        // The ask's own result is the answer the card settles with; its payload is prompt text for
        // the model, including the line attributing the answer to whoever answered.
        "tool_result" => {
            if tool_name(row) == ASK_USER_QUESTION {
                None
            } else {
                Some("tool")
            }
        }
        "notice" => Some("notice"),
        _ => None,
    }
}

/// The rows of one page as the items a chat renders, oldest first. The `seq` is the row's own number
/// in the conversation - its place in the transcript plus the rows that transcript replaced, so a
/// page names the rows it skipped and is still paged by them. The `scan` rows at the front are read
/// only to find the turn the page opens inside, and the rows past `take` only to finish the last
/// item: neither is emitted.
fn history_items(
    transcript: &str,
    base: u32,
    rows: &[RowJson],
    scan: usize,
    take: usize,
) -> Vec<Value> {
    let rows: Vec<HistoryRow> = rows
        .iter()
        .map(|(seq, _, kind, json, ts)| (u64::from(*seq), kind.as_str(), json.as_str(), *ts))
        .collect();
    history_items_of(transcript, u64::from(base), &rows, scan, take)
}

/// One row as the history mapping reads it: `(seq, kind, item_json, ts)`. A Claude Code
/// transcript has no store ordinal, so its `seq` is a byte offset and needs the wider type.
pub(crate) type HistoryRow<'a> = (u64, &'a str, &'a str, u64);

/// The rows as items, with `base` added to the `seq` each one carries: the conversation's ordinal
/// rather than the transcript's. `turn_id` stays the row's own id, so the same row read from the
/// live stream is named by the same one.
pub(crate) fn history_items_of(
    transcript: &str,
    base: u64,
    rows: &[HistoryRow<'_>],
    scan: usize,
    take: usize,
) -> Vec<Value> {
    // Two readings of one row, on purpose. The JSON is what the vocabulary and the words of a row
    // are decided from; the `TranscriptItem` is what a tool fence is built from, because the call
    // arguments and the edit excerpts a fence needs are only in the type the daemon wrote.
    let parsed: Vec<(Value, Option<TranscriptItem>)> = rows
        .iter()
        .map(|(_, _, json, _)| {
            let row = serde_json::from_str::<Value>(json).unwrap_or(Value::Null);
            let item = serde_json::from_value::<TranscriptItem>(row.clone()).ok();
            (row, item)
        })
        .collect();
    let roles: Vec<Option<&'static str>> = parsed
        .iter()
        .zip(rows.iter())
        .map(|((row, _), (_, kind, _, _))| history_role(kind, row))
        .collect();
    // A settled question carries its answer as the row right after it, written by the same
    // settlement. It is read here rather than replayed as a message of its own, so an answer that
    // is a card's note is not shown twice.
    let mut settled: Vec<Option<String>> = vec![None; rows.len()];
    let mut answer_of: Vec<bool> = vec![false; rows.len()];
    for i in 0..roles.len() {
        if roles[i] == Some("card") && roles.get(i + 1) == Some(&Some("user")) {
            settled[i] = Some(row_text(&parsed[i + 1].0));
            answer_of[i + 1] = true;
        }
    }
    // A tool row shows what the call was pointed at and with what. Both live on the assistant row's
    // call and not on the result - the same two facts the stream takes from the call's own event
    // and the assistant's row - so this page's calls are indexed by id first.
    let mut calls: HashMap<String, ToolCall> = HashMap::new();
    for (_, item) in parsed.iter() {
        if let Some(TranscriptItem::Assistant { tool_calls, .. }) = item {
            for call in tool_calls {
                if !call.id.is_empty() {
                    calls.insert(call.id.clone(), call.clone());
                }
            }
        }
    }
    let mut items = Vec::new();
    let mut turns = Turns::default();
    let mut asked: Option<String> = None;
    for (i, (seq, kind, _json, ts)) in rows.iter().enumerate() {
        let (row, item) = &parsed[i];
        let Some(role) = roles[i] else {
            // The ask's result row carries the word the card settles with when no answer row
            // followed it: an abstention, a refusal, a timeout.
            if *kind == "tool_result" && tool_name(row) == ASK_USER_QUESTION {
                asked = Some(outcome_word(&result_outcome(item.as_ref())).to_string());
            }
            continue;
        };
        // The answer row of a question is that card's note and not a message of its own.
        if answer_of[i] {
            continue;
        }
        // A turn is named by the row that opened it: the operator's prompt, or the row that woke
        // the session into a turn of its own (`Turns`). Rows before the first - a resumed header,
        // say - belong to none.
        turns.step(
            &format!("{transcript}.{seq}"),
            kind,
            item.as_ref(),
            Some(row),
        );
        let woke = turns.woke;
        if i < scan || i >= scan + take {
            continue;
        }
        let text = match role {
            "card" => {
                let note = settled[i].clone().or_else(|| asked.take());
                settled_question_block(&row_text(row), note.as_deref())
            }
            "tool" => tool_row(row, item.as_ref(), &calls, *ts),
            _ => row_text(row),
        };
        let mut entry =
            json!({"seq": seq + base, "role": role, "text": text, "ts": ts, "turn_id": turns.turn});
        if role == "notice" {
            let later = parsed[i + 1..].iter().filter_map(|(_, item)| item.as_ref());
            notice_facts(&mut entry, &text, item.as_ref(), later);
        }
        if woke {
            entry["wake"] = json!(true);
        }
        items.push(entry);
    }
    items
}

/// One live transcript row as the history item the stream's `row` event carries: the same keys
/// `history_items_of` builds, with the same text, `of` and `messages`. Only `user` and `notice`
/// rows ride here - assistant text, tools and cards are the stream's own content. `wake` marks the
/// row that opened a wake turn, as the replay marks it.
fn live_row(
    item_id: &str,
    item: &TranscriptItem,
    ts: u64,
    turn: Option<&str>,
    wake: bool,
) -> Option<Value> {
    let seq = item_id.rsplit_once('.')?.1.parse::<u64>().ok()?;
    let row = serde_json::to_value(item).ok()?;
    let role = history_role(letibot_tokencore::store::item_kind(item), &row)?;
    if !matches!(role, "user" | "notice") {
        return None;
    }
    let text = row_text(&row);
    let mut entry = json!({"seq": seq, "role": role, "text": text, "ts": ts, "turn_id": turn});
    if role == "notice" {
        notice_facts(&mut entry, &text, Some(item), []);
    }
    if wake {
        entry["wake"] = json!(true);
    }
    Some(entry)
}

/// What a notice item is, as keys beside its `text`: `of` always, and `messages` when the row
/// carries room messages. Additive: a client that reads only `text` draws what it always drew.
/// `later` is the rows after it, which say whether an offer was taken up.
fn notice_facts<'a>(
    entry: &mut Value,
    text: &str,
    item: Option<&TranscriptItem>,
    later: impl IntoIterator<Item = &'a TranscriptItem>,
) {
    entry["of"] = json!(notice_sort(text, item));
    if let Some(card) = item.and_then(|i| offer_json(i, later)) {
        entry["offer"] = card;
    }
    let messages = room_messages(text);
    if !messages.is_empty() {
        entry["messages"] = Value::Array(messages);
    }
}

/// An offer row's card: what was offered, the headline, the body a click opens, and `mark` - the
/// take-up's word, `null` until the model loads or reads it.
fn offer_json<'a>(
    item: &TranscriptItem,
    later: impl IntoIterator<Item = &'a TranscriptItem>,
) -> Option<Value> {
    let o = letibot_transcript::offer::Offered::of(item)?;
    let mark = o.mark(later);
    Some(json!({
        "kind": o.offer,
        "target": o.target,
        "title": o.title,
        "score": o.score,
        "body": o.body,
        "mark": mark,
    }))
}

/// The notice's sort: the stored kind when the row has one, else the shape its text opens with -
/// `room` for a room message, `meanwhile` for a held batch, the `[tag]` word of any other tagged
/// notice, `parent`/`session`/`peer` for another session's words, `other` for the rest.
fn notice_sort(text: &str, item: Option<&TranscriptItem>) -> String {
    use letibot_plugin::card::readers;
    match item {
        Some(TranscriptItem::Notice { kind, .. }) => {
            return kind.word().to_string();
        }
        Some(TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Peer { .. },
            ..
        }) => return "peer".to_string(),
        _ => {}
    }
    if readers::is_room_line(text) {
        return "room".to_string();
    }
    if let Some(rest) = text.strip_prefix('[')
        && let Some((tag, _)) = rest.split_once(']')
        && !tag.is_empty()
        && tag.chars().all(|c| c.is_ascii_lowercase() || c == ' ')
    {
        return tag.to_string();
    }
    if text.starts_with("message from your parent session `") {
        return "parent".to_string();
    }
    if text.starts_with("message from session `") {
        return "session".to_string();
    }
    "other".to_string()
}

/// Every room message a notice row carries, in order, as `{room, from, seq, text}`. A row joins
/// its deliveries with a blank line and a room message quotes every body line, so a blank line
/// never falls inside one. Only the room's digest is unquoted, and it runs on to the next group.
fn room_messages(text: &str) -> Vec<Value> {
    use letibot_plugin::card::readers;
    let mut groups: Vec<String> = Vec::new();
    let mut open = false;
    for piece in text.split("\n\n") {
        if let Some(m) = readers::room_message_parts(piece) {
            groups.push(piece.to_string());
            open = m.from.is_none();
        } else if open && !piece.starts_with('[') {
            if let Some(last) = groups.last_mut() {
                last.push_str("\n\n");
                last.push_str(piece);
            }
        } else {
            open = false;
        }
    }
    groups
        .iter()
        .filter_map(|g| readers::room_message_parts(g))
        .map(|m| json!({"room": m.room, "from": m.from, "seq": m.seq, "text": m.text}))
        .collect()
}

/// The question as the live stream renders it once it has been answered: the same contract fence,
/// with the answer in `note`. `card_contract` is what the bridge emits at the moment it asks, when
/// nothing has answered, so `settled` and `note` are set here and nothing else is — a chat that
/// renders a live fence renders this one too.
fn settled_question_block(text: &str, note: Option<&str>) -> String {
    let (question, options) = asked_row_parts(text);
    let card = PendingCard {
        req_id: String::new(),
        kind: "question".to_string(),
        summary: question,
        target: String::new(),
        options: vec![],
        choices: options,
        options_note: String::new(),
        because: String::new(),
        // Whose decision it was is not in the row. The answer in `note` is what says.
        owner: CardOwner::Session,
        value: None,
        advice: None,
    };
    let mut contract = card_contract(&card);
    contract["settled"] = json!(true);
    contract["note"] = json!(note.unwrap_or(""));
    card_fence(&contract, &describe_card(&card))
}

/// The question and the offered options out of the row `question_row_text` wrote: `asked:` the
/// question, then `options offered:` and one `- option` line each. A row without the options block
/// is a question with none offered.
fn asked_row_parts(text: &str) -> (String, Vec<String>) {
    let rest = text.strip_prefix(ASKED_PREFIX).unwrap_or(text);
    let (question, offered) = match rest.split_once(ASKED_OPTIONS_MARK) {
        Some((question, offered)) => (question, Some(offered)),
        None => (rest, None),
    };
    let options = offered.map_or_else(Vec::new, |lines| {
        lines
            .lines()
            .filter_map(|line| line.trim().strip_prefix('-'))
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    });
    (question.trim().to_string(), options)
}

/// A tool row as the live stream renders it: the row is read as the result item the daemon wrote
/// and handed to `tool_fence`, which is the one path a tool row becomes a fence. A row this build
/// does not read as a result says so in its fence rather than having an outcome guessed for it.
fn tool_row(
    row: &Value,
    item: Option<&TranscriptItem>,
    calls: &HashMap<String, ToolCall>,
    ts: u64,
) -> String {
    let call_id = row["call_id"].as_str().unwrap_or_default();
    let call = calls.get(call_id);
    let target = call
        .map(|c| display_target(&c.arguments))
        .unwrap_or_default();
    let (payload, edits, ran_ms) = match item {
        Some(TranscriptItem::ToolResult {
            payload,
            edits,
            ran_ms,
            ..
        }) => (payload.clone(), edits.clone(), *ran_ms),
        _ => (row_payload(row).to_string(), Vec::new(), None),
    };
    let facts = stored_facts(
        call.map(|c| c.arguments.as_str()).unwrap_or_default(),
        &payload,
    )
    .timed(ran_ms, ts);
    tool_fence(
        call_id,
        tool_name(row),
        &target,
        &result_outcome(item),
        &payload,
        &edits,
        &facts,
    )
    .0
}

/// What a stored row cannot say for itself: the arguments, which are on the assistant's row, and
/// the whole output's weight and its spill locator. The stream reads both off the daemon's finish
/// event; the store keeps them only as the seam line a spilled payload leaves in itself, which is
/// the same reading `GET /v1/sessions/{model}/tool/{call_id}` makes of the same row.
fn stored_facts(args: &str, payload: &str) -> ToolFacts {
    let mut facts = ToolFacts {
        args: args.to_string(),
        ..ToolFacts::default()
    };
    if let Some(seam) = payload
        .lines()
        .find_map(letibot_transcript::seam::Seam::parse)
    {
        facts.full_bytes = Some(whole_bytes_of(payload, &seam) as u64);
        facts.spill = Some(seam.hash);
    }
    facts
}

/// The row's text. An operator or agent row keeps `parts`; an assistant row keeps `text`.
fn row_text(row: &Value) -> String {
    if let Some(parts) = row["parts"].as_array() {
        let text: Vec<&str> = parts
            .iter()
            .filter(|part| part["kind"].as_str() == Some("text"))
            .filter_map(|part| part["text"].as_str())
            .collect();
        if !text.is_empty() {
            return text.join("\n");
        }
    }
    row["text"].as_str().unwrap_or_default().to_string()
}

/// The outcome a stored row carries, or one that says the row is not shaped as this build reads
/// rows.
fn result_outcome(item: Option<&TranscriptItem>) -> ToolOutcome {
    match item {
        Some(TranscriptItem::ToolResult { outcome, .. }) => outcome.clone(),
        _ => ToolOutcome::NotRun {
            why: "the stored outcome is not one this build reads".into(),
        },
    }
}

/// The tool a result row names.
fn tool_name(row: &Value) -> &str {
    row["name"].as_str().unwrap_or("tool")
}

/// What the tool returned. A result row with no payload returned nothing.
fn row_payload(row: &Value) -> &str {
    row["payload"].as_str().unwrap_or("")
}

/// A caller's own mistake about what to ask for: the row count or cursor is not a row count or
/// cursor.
fn bad_request(why: impl Into<String>) -> (u16, &'static str, String) {
    (400, "bad_request", why.into())
}

/// The session is exposed and its daemon answered, and its rows are still not there to read.
fn store_error(why: impl std::fmt::Display) -> (u16, &'static str, String) {
    (500, "store_error", why.to_string())
}

/// Whether `verb` is a chat's to run, and whose it is: `true` for one head-api answers itself,
/// `false` for one the daemon answers. The error is the `(code, sentence)` for a verb that is not.
fn verb_allowed(verb: &str) -> Result<bool, (&'static str, String)> {
    if CHAT_VERBS.contains(&verb) {
        return Ok(false);
    }
    if CHAT_HEAD_VERBS.contains(&verb) {
        return Ok(true);
    }
    let list = "`GET /v1/sessions/<model>/verbs` lists the ones a chat may run";
    if verb == "restart" {
        return Err((
            "verb_not_allowed",
            format!(
                "`/restart` ends this daemon and starts a new one, which needs the launcher; {list}"
            ),
        ));
    }
    if letibot_harnessd::slash::VERBS.contains(&verb) {
        return Err((
            "verb_not_allowed",
            format!("`/{verb}` is the operator's own command, not one a chat may run; {list}"),
        ));
    }
    Err((
        "unknown_verb",
        format!("`/{verb}` is not a verb the daemon or this server knows; {list}"),
    ))
}

/// `POST /v1/sessions/{model}/verb` with `{"line":"/effort low"}`: one verb, asked for by name -
/// never a guess about a chat message. Everything decidable from the line is decided before
/// the session is reached, so a refusal costs no attach.
fn verb_route(stream: &mut TcpStream, server: &Server, label: &str, model: &str, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let Some(line) = v.get("line").and_then(Value::as_str).map(str::trim) else {
        return api_error(
            stream,
            400,
            "no_line",
            "`line` is required: the verb as a head types it, `/effort low`",
        );
    };
    let Some(rest) = line
        .strip_prefix('/')
        .map(str::trim)
        .filter(|r| !r.is_empty())
    else {
        return api_error(
            stream,
            400,
            "unknown_verb",
            &format!(
                "`{line}` is not a verb: the line begins with `/` and a verb's name, `/effort low`"
            ),
        );
    };
    let (verb, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let head_side = match verb_allowed(verb) {
        Ok(head_side) => head_side,
        Err((code, why)) => return api_error(stream, 400, code, &why),
    };
    if verb == "rename" && args.trim().is_empty() {
        return api_error(
            stream,
            400,
            "no_title",
            "`/rename TITLE` takes the new title on the line",
        );
    }
    let row = match addressed(server, model) {
        Ok(row) => row,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    let answer = if head_side {
        head_verb(&mut live, &row, verb, args)
    } else {
        daemon_verb(&mut live, rest)
    };
    live.detach();
    match answer {
        Ok((ok, text)) => reply::json(
            stream,
            200,
            None,
            &json!({ "verb": verb, "ok": ok, "text": text }),
        ),
        Err(why) => openai_error(stream, 502, &why),
    }
}

/// The verbs head-api answers itself, each with the frame the TUI's keystroke sends. The daemon
/// answers none of them with a slash reply, so `text` is this server's account of what it asked.
fn head_verb(
    live: &mut Live,
    row: &Exposed,
    verb: &str,
    args: &str,
) -> Result<(bool, String), String> {
    let title = args.trim();
    let said = match verb {
        "compact" => live.client.compact(0).map(|_| COMPACT_ASKED.to_string()),
        "rename" => live
            .client
            .rename_session(&row.session_id, title)
            .map(|_| format!("the session is titled `{title}`")),
        "archive" => live
            .client
            .archive_session(&row.session_id, "archived from the head API")
            .map(|_| "the session is archived".to_string()),
        "close" => {
            let who = live.client.head_id().to_string();
            live.client
                .close_named(&row.session_id, &who, "closed from the head API")
                .map(|_| "the session's holds are released".to_string())
        }
        other => {
            return Err(format!(
                "`/{other}` is not a verb this server answers itself"
            ));
        }
    };
    said.map(|text| (true, text))
        .map_err(|e| format!("could not send the verb: {e}"))
}

/// Send a daemon verb through `Slash` - the door `leticode_send` opens for `/models` - and wait
/// for THIS line's reply: a `slash`/`slash_refused` warning whose echo is the line. The verdict is
/// the daemon's own, so a refusal comes back as `ok: false` with its sentence.
fn daemon_verb(live: &mut Live, rest: &str) -> Result<(bool, String), String> {
    live.client
        .slash(0, rest)
        .map_err(|e| format!("could not send the verb: {e}"))?;
    let deadline = Instant::now() + VERB_PATIENCE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "the session did not answer `/{rest}` within {VERB_PATIENCE:?}: the verb was sent \
                 once and may still apply"
            ));
        }
        match live.rx.recv_timeout(left.min(HEARTBEAT)) {
            Ok(Inbound::Frame(ServerFrame::Event(env))) => {
                let _ = live.client.ack(Ack {
                    seq: env.seq,
                    rendered: 1,
                    filtered: 0,
                });
                if let SessionEvent::Warning { code, detail, .. } = &env.event
                    && let Some(ok) = letibot_sessionlog::slash_verdict(code)
                {
                    let said = SlashSaid::of(detail, ok);
                    if said.line == rest {
                        return Ok((ok, said.said));
                    }
                }
            }
            Ok(Inbound::Frame(ServerFrame::Rejected { reason, .. })) => {
                return Err(format!("the daemon refused the verb frame: {reason}"));
            }
            Ok(Inbound::Frame(ServerFrame::Bye { reason, .. })) => {
                return Err(format!("the daemon closed this connection: {reason}"));
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("the head's event feed stopped".into());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// A session's model and mode, moved from the chat
// ---------------------------------------------------------------------------

/// Whether a warning code is the daemon's answer to a model switch whose MOMENT the round in
/// flight reads. Such a line gets no slash reply at all (`harness/hub_io::switch_asked`), so these
/// two and the slash pair together are the whole of what a `/models` line is answered with.
fn switch_verdict(code: &str) -> Option<bool> {
    match code {
        "model_switch_pending" => Some(true),
        "model_switch_not_applied" => Some(false),
        _ => None,
    }
}

/// The moments a `POST …/model` may name: the chat's spelling and the daemon's `/models` word for
/// it. Both spellings of each are taken because `models.pending` publishes the daemon's, and a
/// client that read the moment off that row sends it straight back.
const WHEN_MOMENTS: &[(&str, &str)] = &[
    ("now", "now"),
    ("turn_end", "turn-end"),
    ("turn-end", "turn-end"),
    ("next_round", "next-round"),
    ("next-round", "next-round"),
    ("on_compaction", "on-compaction"),
    ("on-compaction", "on-compaction"),
];

/// The moment a body with no `when` means: the one that cannot interrupt a call in flight.
const DEFAULT_WHEN: &str = "turn-end";

/// The moment a body's `when` names, in the daemon's spelling, or the sentence that says it names
/// nothing. A word that is not a moment is never taken as the default: an unanswered `when` is the
/// caller's typo, and the default would move the conversation at a moment they did not choose.
fn when_word(body: &Value) -> Result<&'static str, String> {
    let Some(w) = body.get("when") else {
        return Ok(DEFAULT_WHEN);
    };
    let w = w.as_str().map(str::trim).unwrap_or_default();
    WHEN_MOMENTS
        .iter()
        .find(|(api, _)| *api == w)
        .map(|(_, daemon)| *daemon)
        .ok_or_else(|| {
            format!(
                "`{w}` names no moment: `when` is `now`, `turn_end`, `next_round` or \
                 `on_compaction`, or left off for the turn's end"
            )
        })
}

/// A moment as the chat reads it back: the daemon's word with its hyphens turned to the
/// underscores every other field of this API uses.
fn moment_of(word: &str) -> String {
    word.replace('-', "_")
}

/// One row of the daemon's `Settings` answer by its key.
fn settings_row<'a>(rows: &'a [SettingRow], key: &str) -> Option<&'a SettingRow> {
    rows.iter().find(|r| r.key == key)
}

/// The doors a comma-joined row names: `models.keys` and `models.keyless` are one door per word.
fn doors_of(rows: &[SettingRow], key: &str) -> HashSet<String> {
    settings_row(rows, key)
        .map(|r| {
            r.value
                .split(',')
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The model that answers this conversation, as the daemon's `model` row spells it.
fn current_of(rows: &[SettingRow]) -> Option<String> {
    settings_row(rows, MODEL_KEY).map(|r| r.value.clone())
}

/// The window a facts line spells - `262k window · $0.14 in / $0.60 out per M` - or `None` where
/// the catalogue says nothing. The count is the rounded one the TUI draws (`1M`, `393k`, `512`), so
/// this reads back what the row carries rather than pretending to a precision it does not have.
fn window_of(facts: &str) -> Option<u64> {
    let mut words = facts.split_whitespace();
    while let Some(w) = words.next() {
        // `window unknown` and `window and price not in the catalogue` put the WORD where the count
        // belongs. That is silence, and silence is not a zero.
        if w == "window" {
            return None;
        }
        if words.next()? == "window" {
            return token_count(w);
        }
    }
    None
}

/// A token count as [`letibot_provider::catalogue::tokens`] writes it: `1M`, `393k`, `512`.
fn token_count(w: &str) -> Option<u64> {
    let (digits, mult) = match w.strip_suffix('M') {
        Some(n) => (n, 1_000_000),
        None => match w.strip_suffix('k') {
            Some(n) => (n, 1_000),
            None => (w, 1),
        },
    };
    digits.parse::<u64>().ok().map(|n| n * mult)
}

/// `GET …/models`'s body, off the daemon's `model`, `models.facts`, `models.keys` and
/// `models.keyless` rows: only the rows this box can TAKE - a door a key is held for, or one that
/// needs no credential at all - with the conversation's own row always kept, so `current` is one of
/// `models` even on a box that has since lost the key it was started with.
fn models_json(rows: &[SettingRow]) -> Result<Value, String> {
    let model = settings_row(rows, MODEL_KEY)
        .ok_or_else(|| "the daemon answered no `model` row".to_string())?;
    let current = model.value.clone();
    let facts = settings_row(rows, MODEL_FACTS_KEY);
    let keyed = doors_of(rows, MODEL_KEYS_KEY);
    let keyless = doors_of(rows, MODEL_KEYLESS_KEY);
    let ours = doors_of(rows, MODEL_SELF_KEY);
    let down = doors_of(rows, MODEL_DOWN_KEY);
    // One label per choice, where the daemon publishes one: `Claude Code · opus5.5` over `claude/opus5.5`.
    let labels = settings_row(rows, MODEL_LABELS_KEY)
        .map(|r| r.choices.as_slice())
        .unwrap_or_default();
    let mut list: Vec<Value> = Vec::new();
    for (i, name) in model.choices.iter().enumerate() {
        let door = name.split('/').next().unwrap_or(name);
        let keyless_row = keyless.contains(name) || keyless.contains(door);
        if !keyless_row && !keyed.contains(door) && name != &current {
            continue;
        }
        // A down door keeps its row, said in the label too, so a client that reads only the
        // label still shows why the row will not answer.
        let available = !down.contains(door);
        let label = labels
            .get(i)
            .filter(|l| !l.is_empty())
            .cloned()
            .unwrap_or_else(|| letibot_sessionlog::protocol::model_shown(name));
        let mut row = json!({
            "id": name,
            "label": if available { label } else { format!("{label} (down)") },
            "window": facts
                .and_then(|f| f.choices.get(i))
                .and_then(|line| window_of(line)),
            "hosting": if keyless_row || ours.contains(door) { "self" } else { "cloud" },
            "available": available,
            "current": name == &current,
        });
        // Additive: a row that runs on Claude Code says which engine answers, so a chat can draw
        // it apart from a door and start a session on it.
        if letibot_harnessd::claude_engine::Choice::parse(name).is_some() {
            row["engine"] = json!("claude-code");
        }
        list.push(row);
    }
    Ok(json!({ "current": current, "models": list }))
}

/// `GET /v1/sessions/{model}/models`: the TUI's model picker, read over the same `Settings` frame
/// the TUI asks for. Which doors a box holds keys for is a fact of the box, so the list is not a
/// contract; its SHAPE is, and this is the one reading of the rows.
fn session_models_route(stream: &mut TcpStream, server: &Server, model: &str) {
    let row = match target(server, model) {
        Ok(r) => r,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    // A stopped or busy daemon still has a stored model: the chip shows it instead of an error,
    // like the status and modes routes do. `live: false` says the list is not the daemon's.
    let body = row.socket.as_ref().and_then(|socket| {
        let identity = format!("{IDENTITY_PREFIX}:models");
        let mut live = attach_live(socket, &row.session_id, &identity).ok()?;
        let body = live.settings().and_then(|rows| models_json(&rows)).ok();
        live.detach();
        body
    });
    match body {
        Some(v) => reply::json(stream, 200, None, &v),
        None => {
            let stored = store_row(server, &row.session_id);
            let current = session_llm(None, stored.as_ref());
            reply::json(
                stream,
                200,
                None,
                &json!({
                    "current": current,
                    "models": [{ "id": current, "label": letibot_sessionlog::protocol::model_shown(&current), "current": true }],
                    "live": false,
                }),
            );
        }
    }
}

/// When the switch the chat asked for takes: `now` when the row already names the model asked for,
/// else the moment the daemon parked it for, so a `turn_end` answer does not read as already
/// switched. `models.pending` is published by the TURN, so a line the round has not taken up leaves
/// no row; then the moment is the one the line named.
fn applies_of(
    before: Option<&str>,
    current: &str,
    want: &str,
    when: &str,
    rows: &[SettingRow],
) -> String {
    if current == want {
        return "now".to_string();
    }
    if let Some(w) = settings_row(rows, MODELS_PENDING_KEY).and_then(|r| r.choices.first()) {
        return moment_of(w);
    }
    if before.is_some_and(|b| b == current) {
        return moment_of(when);
    }
    "now".to_string()
}

/// The too-small-window refusal, which the daemon says as one sentence holding both counts
/// (`harness/models.rs::too_small_for_it`), read back as the two numbers a chip compares. The
/// sentence travels as the message; these are the same numbers in a form a client can act on.
fn window_too_small(said: &str) -> Option<(u64, u64)> {
    let resident = number_after(said, "holds about ")?;
    let window = number_after(said, "window is ")?;
    Some((resident, window))
}

/// The number written after `mark`, up to the first character that is not a digit.
fn number_after(said: &str, mark: &str) -> Option<u64> {
    let digits: String = said
        .split(mark)
        .nth(1)?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// `POST /v1/sessions/{model}/model` with `{"llm": "provider/model", "when": "turn_end"}`: the
/// daemon's own `/models` line, sent over a head and answered with what the rows say once the
/// daemon has answered. The daemon's no to the line is this box's no to the door - 400
/// `unknown_model`, in the daemon's words - except a too-small window, which is a count and not a
/// name.
fn session_model_route(stream: &mut TcpStream, server: &Server, model: &str, body: &[u8]) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let want = v
        .get("llm")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let when = match when_word(&v) {
        Ok(w) => w,
        Err(why) => return api_error(stream, 400, "bad_when", &why),
    };
    if want.is_empty() {
        return api_error(
            stream,
            400,
            "unknown_model",
            "`llm` is required: the door to answer this conversation on, `provider/model`, or \
             `local` for the daemon's own server",
        );
    }
    let row = match addressed(server, model) {
        Ok(r) => r,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let identity = format!("{IDENTITY_PREFIX}:model");
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    let line = format!("models {want} {when}");
    // A moment that is not `now` needs to be read on both sides of the line: the row that says a
    // switch waits is published by the turn, and a turn that has not taken the line up yet has
    // published nothing. `now` cannot wait, so its answer is one round-trip.
    let before = if when == "now" {
        None
    } else {
        live.settings().ok().and_then(|r| current_of(&r))
    };
    let req = match live.client.slash(0, &line) {
        Ok(r) => r,
        Err(e) => {
            live.detach();
            return openai_error(stream, 502, &format!("could not send the switch: {e}"));
        }
    };
    let said = live.line_said(&line, &req);
    // Read after the answer, never before: `current` and `models.pending` are what say whether the
    // line moved the session now or parked it for a moment.
    let rows = live.settings();
    live.detach();
    let said = match said {
        Err(why) => return openai_error(stream, 502, &why),
        Ok(said) => said,
    };
    if let Err(why) = said {
        if let Some((resident, window)) = window_too_small(&why) {
            return reply::json(
                stream,
                409,
                None,
                &json!({
                    "error": {
                        "code": "window_too_small",
                        "message": why,
                        "resident": resident,
                        "window": window,
                    }
                }),
            );
        }
        return api_error(stream, 400, "unknown_model", &why);
    }
    let rows = match rows {
        Ok(r) => r,
        Err(why) => return openai_error(stream, 502, &why),
    };
    let current = current_of(&rows).unwrap_or_default();
    reply::json(
        stream,
        200,
        None,
        &json!({
            "current": current,
            "applies": applies_of(before.as_deref(), &current, want, when, &rows),
        }),
    );
}

/// How a `POST …/mode` ends. `Asked` carries the card's id: the point did not move, and a person
/// at a terminal is the one who moves it.
enum ModeMove {
    Moved,
    Asked(String),
    /// The daemon's own no, in its words.
    Refused(String),
    /// The frame could not be sent, or nothing answered it: the daemon's business, not the
    /// caller's, and a 502 rather than a 4xx.
    Broken(String),
}

/// `POST /v1/sessions/{model}/mode` with `{"mode": "default"}`: one of the session's permission
/// points, in the words the daemon's own parser takes (`letibot_tools::mode::Mode::parse`, which
/// is how a head types `/mode`), answered as the daemon's `mode` row spells the point - so
/// `default` answers `always-ask` and `writes-allowed` answers `writes allowed`.
///
/// `allow-all` is the one point this server may not grant on a program's word. It asks.
fn session_mode_route(
    stream: &mut TcpStream,
    server: &Server,
    label: &str,
    model: &str,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let word = v
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let mode = match letibot_tools::mode::Mode::parse(word) {
        Ok(m) => m,
        Err(why) => return api_error(stream, 400, "unknown_mode", &why),
    };
    let row = match addressed(server, model) {
        Ok(r) => r,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    let moved = if mode.name == ALLOW_ALL {
        ask_allow_all(&mut live, server, &row, mode.name)
    } else {
        move_a_point(&mut live, mode.name)
    };
    // Detaching is not withdrawing: only a session closing takes an ask back
    // (`Sessions`' close path), so the card stands in front of the terminal that was shown it.
    live.detach();
    match moved {
        ModeMove::Moved => reply::json(stream, 200, None, &json!({ "mode": mode.name })),
        ModeMove::Asked(pending) => {
            reply::json(stream, 202, None, &json!({ "pending_card": pending }))
        }
        ModeMove::Refused(why) => api_error(stream, 409, "refused", &why),
        ModeMove::Broken(why) => openai_error(stream, 502, &why),
    }
}

/// `POST /v1/sessions/{model}/visibility` with `{"visible": true}`: whether a person is looking at
/// this conversation now, which decides which server queue its next model request claims.
///
/// The daemon holds the rule and the grace clock; this carries the fact on the head identity the
/// page's pings use. A POST and not a verb: a focus change is not a typed line.
fn session_visibility_route(
    stream: &mut TcpStream,
    server: &Server,
    label: &str,
    model: &str,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let Some(visible) = v.get("visible").and_then(Value::as_bool) else {
        return api_error(
            stream,
            400,
            "no_visible",
            "the body is `{\"visible\": true}` or `{\"visible\": false}`",
        );
    };
    let row = match addressed(server, model) {
        Ok(r) => r,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    if live.proto < HEAD_VISIBILITY_SINCE {
        let proto = live.proto;
        live.detach();
        return api_error(
            stream,
            502,
            "daemon_too_old",
            &format!(
                "the daemon holding this session does not take a head's visibility word: it speaks \
                 protocol {proto}, below {HEAD_VISIBILITY_SINCE}; restart it to say so"
            ),
        );
    }
    let said = live.client.head_visible(visible);
    // The word is the whole request: nothing to read back and no answer to wait for.
    live.detach();
    match said {
        Ok(()) => reply::json(stream, 200, None, &json!({ "visible": visible })),
        Err(why) => openai_error(stream, 502, &format!("could not tell the daemon: {why}")),
    }
}

/// Move the session to a point that needs nobody's consent and read the daemon's answer: `mode_set`
/// is its yes, `mode_set_refused` and `mode_unknown` its no.
fn move_a_point(live: &mut Live, name: &str) -> ModeMove {
    let req = match live.client.set_mode(0, name, false) {
        Ok(r) => r,
        Err(e) => return ModeMove::Broken(format!("could not send the mode: {e}")),
    };
    match live.mode_said(&req) {
        Err(why) => ModeMove::Broken(why),
        Ok(Ok(_said)) => ModeMove::Moved,
        Ok(Err(why)) => ModeMove::Refused(why),
    }
}

/// Ask a person to confirm `allow-all`. The daemon poses that card in front of a terminal's head
/// only, never the asker's, so this head learns nothing about a card that was posed: the absence of
/// a refusal within [`CONSENT_PATIENCE`] is what says it stands. The daemon's refusal - no head to
/// confirm on - arrives against the request id, and is the answer to the POST.
fn ask_allow_all(live: &mut Live, server: &Server, row: &Exposed, name: &str) -> ModeMove {
    let req = match live.client.mode_confirm(0, name, "") {
        Ok(r) => r,
        Err(e) => return ModeMove::Broken(format!("could not ask for the confirmation: {e}")),
    };
    // The daemon's id for the card (`Harness::ask_mode_confirm`): this head, the ask's own id.
    let pending = format!("{}:{req}", live.head_id);
    // Posed before the answer is read: a person at a terminal could settle it inside this window,
    // and a record written after the settle landed would stand in the dock with nothing behind it.
    server.pose_consent(ConsentAsk {
        session_id: row.session_id.clone(),
        req_id: pending.clone(),
        name: name.to_string(),
        created_ms: now_ms(),
    });
    let refused = live.frames_until(CONSENT_PATIENCE, |frame| match frame {
        ServerFrame::Rejected {
            client_request_id,
            reason,
            ..
        } if client_request_id == &req => Some(reason.clone()),
        _ => None,
    });
    match refused {
        // The card was never posed, so the dock's copy comes back down with the answer.
        Err(why) => {
            server.settle_consent(&row.session_id, &pending);
            ModeMove::Broken(why)
        }
        Ok(Some(reason)) => {
            server.settle_consent(&row.session_id, &pending);
            ModeMove::Refused(reason)
        }
        Ok(None) => {
            // The 202 ends this head's life and the answer is a person's, at a terminal, whenever
            // they get to it. The watch head is only attached on a server that was told where to
            // notify, so the ask watches over its own dock copy.
            let consents = server.consents.clone();
            let socket = row.socket.clone();
            let session = row.session_id.clone();
            let held = pending.clone();
            let _ = std::thread::Builder::new()
                .name("head-api-consent".into())
                .spawn(move || settle_when_asked(&consents, &socket, &session, &held));
            ModeMove::Asked(pending)
        }
    }
}

/// One head on the session until the daemon settles `req_id`, and the dock's copy of the
/// confirmation comes down with it. Only a person's head may answer, and they may do it long after
/// the request that asked is gone; a session this head cannot attach to has no ask to settle.
fn settle_when_asked(
    consents: &Arc<std::sync::Mutex<HashMap<String, ConsentAsk>>>,
    socket: &Path,
    session: &str,
    req_id: &str,
) {
    let Ok(mut live) = attach_live(socket, session, CONSENT_WATCH_IDENTITY) else {
        return;
    };
    let _ = live.frames_until(CONSENT_SETTLE_PATIENCE, |frame| match frame {
        ServerFrame::ModeSettled {
            req_id: settled, ..
        } if settled == req_id => Some(()),
        _ => None,
    });
    let mut g = consents.lock().unwrap_or_else(|e| e.into_inner());
    if g.get(session).is_some_and(|a| a.req_id == req_id) {
        g.remove(session);
    }
}

/// The dock's copy of a mode confirmation. The daemon never poses one in front of a `remote` head,
/// so the dock cannot read it off the session's open decisions and this server's own record of the
/// ask is the only copy left. `kind` is its own because answering it is not an `Answer` frame.
fn consent_json(ask: &ConsentAsk) -> Value {
    let mut v = json!({
        "req_id": ask.req_id,
        "kind": "mode",
        "title": format!("Set this session to `{}`?", ask.name),
        "body": format!(
            "A program asked for `{}`: every write, command and network call goes through \
             unasked. A person answers this at a terminal; the answer sent here is refused.",
            ask.name
        ),
        "choices": [
            { "index": 1, "label": format!("Yes - `{}`", ask.name) },
            { "index": 2, "label": "No" },
        ],
        "free_reply": false,
        "created_ms": ask.created_ms,
    });
    CardOwner::Session.add_to(&mut v);
    v
}

/// A dock answer to a mode confirmation, forwarded as the daemon's `ModeConsent`. The daemon
/// refuses it - a program's head is not a person and cannot give the consent - and the
/// refusal is the answer this route gives: the card stays up for the terminal that was shown it,
/// so the record is NOT taken down here.
fn consent_answer(
    stream: &mut TcpStream,
    server: &Server,
    row: &Exposed,
    label: &str,
    req_id: &str,
    choice: Option<i64>,
    text: Option<&str>,
) {
    let yes = match (choice, text) {
        (Some(n), _) => n == 1,
        (None, Some(_)) => {
            return card_error(stream, 400, "a mode card takes `choice`, not `text`");
        }
        (None, None) => return card_error(stream, 400, "`choice` is required"),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return card_error(stream, 502, &why),
    };
    let req = match live.client.mode_consent(0, req_id, yes) {
        Ok(r) => r,
        Err(e) => {
            live.detach();
            return card_error(stream, 502, &format!("could not send the answer: {e}"));
        }
    };
    let settled = live.frames_until(VERB_PATIENCE, |frame| match frame {
        ServerFrame::Rejected {
            client_request_id,
            reason,
            ..
        } if client_request_id == &req => Some(Err(reason.clone())),
        ServerFrame::ModeSettled {
            req_id: settled, ..
        } if settled == req_id => Some(Ok(())),
        _ => None,
    });
    live.detach();
    match settled {
        Err(why) => card_error(stream, 502, &why),
        // The point moved after all - a daemon that let this head answer - so the dock's copy of
        // the card is no longer anybody's question.
        Ok(Some(Ok(()))) => {
            server.settle_consent(&row.session_id, req_id);
            reply::json(
                stream,
                200,
                None,
                &json!({ "answered": true, "follow": false }),
            )
        }
        // The daemon's refusal of a program's consent. The card stands.
        Ok(Some(Err(why))) => card_error(stream, 409, &why),
        Ok(None) => card_error(
            stream,
            502,
            "the daemon did not answer the consent frame; the card is still open",
        ),
    }
}

/// The client listed `fence` in `letibot.fences`: a fence newer than a deployed chat is sent only
/// to a chat that said it reads it.
fn reads_fence(body: &Value, fence: &str) -> bool {
    letibot_wire::fence::requested(body, fence)
}

fn chat_route(stream: &mut TcpStream, server: &Server, label: &str, owner: bool, body: &[u8]) {
    let v: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return openai_error(stream, 400, &format!("the body is not JSON: {e}")),
    };
    let model = v
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let streaming = v.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let reads_media = reads_fence(&v, MEDIA_FENCE);
    let follow = v
        .get("letibot")
        .and_then(|l| l.get("follow"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if follow && !streaming {
        return openai_error_code(
            stream,
            400,
            "follow_needs_stream",
            "a follow completion needs `stream: true`",
        );
    }
    // `delivery` belongs to a prompt. A follow completion sends none, so a body that asks
    // for a lane while following is refused by name rather than quietly dropping the ask.
    if follow && v.get("delivery").is_some() {
        return openai_error_code(
            stream,
            400,
            "delivery_needs_prompt",
            "`delivery` belongs to a prompt; a follow completion sends none",
        );
    }
    let delivery = match delivery_of(&v) {
        Ok(d) => d,
        Err(why) => return openai_error_code(stream, 400, "unknown_delivery", &why),
    };
    let text = if follow {
        None
    } else {
        let Some(text) = last_user_message(&v) else {
            return openai_error(
                stream,
                400,
                "no user message: send `messages` with at least one role `user` and non-empty content",
            );
        };
        Some(text)
    };
    // How long the session took to come back, when this request had to wake it. The stream
    // says so, because the wait is the resume's own and a minute of silence needs a reason.
    let mut woken: Option<Duration> = None;
    let row = match resolve_exposed(server, &model) {
        Ok(Some(r)) if server.reaches_row(label, owner, &r) => r,
        Ok(Some(_)) => return openai_error(stream, 404, &no_session_said(&model)),
        Ok(None) => {
            // Not up. It may still be a session the store exposes and `/v1/models` lists as
            // `stopped`. An owner's token wakes it through the same path
            // `POST /v1/sessions/<id>/wake` takes - same folder, same stored model and point - and
            // the stream opens by saying it happened. Every other token gets the refusal and no
            // wake it did not ask for.
            let Some(stored) = exposed_row_in_store(server, &model)
                .filter(|s| server.reaches(label, owner, &[&s.id, &model]))
            else {
                return openai_error(
                    stream,
                    404,
                    &format!(
                        "no exposed session `{model}`; `GET /v1/models` lists the sessions with \
                         `/remote-control on`"
                    ),
                );
            };
            if !owner {
                return api_error(
                    stream,
                    404,
                    "session_stopped",
                    &format!(
                        "`{model}` is stopped: its daemon is not running. An owner token wakes it \
                         with `POST /v1/sessions/{}/wake`; this one may not, so nothing was sent.",
                        stored.id
                    ),
                );
            }
            let at = Instant::now();
            match wake_session(&server.store, &stored.id, &stored.workspace_root, None) {
                Ok(Wake::Live) => woken = Some(at.elapsed()),
                Ok(Wake::Waking) => {
                    return api_error(
                        stream,
                        503,
                        "session_waking",
                        &format!(
                            "`{model}` is being resumed and is not live yet; send it again in a \
                             moment - nothing was sent."
                        ),
                    );
                }
                Err(why) => {
                    return api_error(
                        stream,
                        502,
                        "wake_failed",
                        &format!("`{model}` is stopped and waking it did not work: {why}"),
                    );
                }
            }
            match resolve_exposed(server, &model) {
                Ok(Some(r)) => r,
                Ok(None) => {
                    return api_error(
                        stream,
                        502,
                        "wake_failed",
                        &format!("`{model}` was woken and `GET /v1/models` still does not list it"),
                    );
                }
                Err(why) => return openai_error(stream, 500, &why),
            }
        }
        Err(why) => return openai_error(stream, 500, &why),
    };
    server.remember_request(&row.session_id, label, &model);
    server.begin_request(&row.session_id);
    let _active = Active {
        server,
        session: row.session_id.clone(),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };

    if follow {
        if !live.turn_in_flight {
            let body = {
                let mut e = Emitter::new(stream, streaming, &row.model_id);
                let _ = e.chunk(json!({ "content": "" }), None);
                e.conclude("stop")
            };
            live.detach();
            if let Some(body) = body {
                reply::json(stream, 200, None, &body);
            }
            return;
        }
        return run_completion(
            stream,
            server,
            &row,
            &mut live,
            (streaming, reads_media),
            None,
            Vec::new(),
        );
    }
    let text = text.expect("a non-follow completion has a user message");
    if text == "/stop" {
        return stop_route(stream, &row, &mut live, streaming);
    }

    // A chat message is ALWAYS a prompt; cards are answered only through `POST /v1/cards/answer`.
    // `steer` joins a running turn at its next step boundary, `queue` waits behind it, and a body
    // that names neither is `lane_for`'s.
    //
    // A daemon older than `CHAT_HEAD_SINCE` takes this head as a PEER and would sign the person's
    // words as `librechat:<account>`, which the model reads as another agent. Say so and send
    // nothing.
    if live.proto < letibot_sessionlog::CHAT_HEAD_SINCE {
        return openai_error_code(
            stream,
            502,
            "chat_head_unsupported",
            &format!(
                "that session's daemon speaks protocol {}, which does not know a chat head: it \
                 would file your words as `{}`'s instead of as yours. Restart that daemon from the \
                 installed build and send it again. Nothing was sent.",
                live.proto, identity
            ),
        );
    }

    let delivery = lane_for(delivery, live.before_first_output);
    let steered = delivery == PromptDelivery::Steer && live.turn_in_flight;
    let client_request_id =
        match live
            .client
            .prompt_delivered(0, &text, Vec::new(), None, None, delivery)
        {
            Ok(id) => id,
            Err(e) => return openai_error(stream, 502, &format!("could not send the prompt: {e}")),
        };
    // The stream's opening paragraphs, in order: that the session had to be woken, then that this
    // prompt joined a turn that was already running.
    let mut opening: Vec<String> = Vec::new();
    if let Some(waited) = woken {
        let notice = woken_notice();
        opening.push(notice_block(
            &notice,
            waited.as_millis() as u64,
            &notice_id(&notice.code, letibot_sessionlog::registry::now_ms()),
            &row.session_id,
        ));
    }
    if steered {
        opening.push(delivery_block(live.running.as_deref().unwrap_or_default()));
    }
    run_completion(
        stream,
        server,
        &row,
        &mut live,
        (streaming, reads_media),
        Some((text.clone(), client_request_id)),
        opening,
    );
}

/// Follow the attached turn as a completion and write its answer, then detach. `wait` is the
/// prompt's own row to skip past; `None` follows the turn already running from now on.
/// `opening` is what the stream says before it follows the turn - the wake, the delivery - each in
/// a paragraph of its own.
fn run_completion(
    stream: &mut TcpStream,
    server: &Server,
    row: &Exposed,
    live: &mut Live,
    (streaming, reads_media): (bool, bool),
    wait: Option<(String, String)>,
    opening: Vec<String>,
) {
    let outcome = {
        let mut emitter = Emitter::new(stream, streaming, &row.model_id);
        emitter.reads_media = reads_media;
        let end = if emit_opening(&mut emitter, &opening) {
            follow_turn(
                &mut emitter,
                live,
                server,
                &row.session_id,
                Path::new(&row.workspace),
                wait,
            )
        } else {
            FollowEnd::ClientGone
        };
        match end {
            FollowEnd::Card => Ok(emitter.conclude("stop")),
            FollowEnd::Interrupted => {
                let _ = emitter.stopped();
                Ok(emitter.conclude("stop"))
            }
            FollowEnd::Ended | FollowEnd::ClientGone => Ok(emitter.conclude("stop")),
            FollowEnd::Failed(why) => Err((emitter, why)),
            FollowEnd::Timeout => {
                // The deadline ends the completion with the notice in its text and the route
                // to pick the running turn up again - never a 502 a client retries as a failure.
                let notice = turn_continues_notice();
                let _ = emit_notice(
                    &mut emitter,
                    &notice_block(
                        &notice,
                        server.turn_patience.as_millis() as u64,
                        &notice_id(&notice.code, letibot_sessionlog::registry::now_ms()),
                        &row.session_id,
                    ),
                );
                Ok(emitter.conclude("stop"))
            }
            FollowEnd::NoReply {
                patience,
                taken,
                activity,
            } => {
                // The deadline ends the completion with the notice in its text, not a 502
                // an empty chat bubble hides and a client retries.
                let notice = no_reply_notice(patience, taken, &activity);
                let _ = emit_notice(
                    &mut emitter,
                    &notice_block(
                        &notice,
                        patience.as_millis() as u64,
                        &notice_id(&notice.code, letibot_sessionlog::registry::now_ms()),
                        &row.session_id,
                    ),
                );
                Ok(emitter.conclude("stop"))
            }
        }
    };
    live.detach();
    match outcome {
        Ok(Some(body)) => reply::json(stream, 200, None, &body),
        Ok(None) => {}
        Err((mut emitter, why)) => {
            let body = emitter.failed(&why);
            if let Some(body) = body {
                reply::json(stream, 502, None, &body);
            }
        }
    }
}

/// `GET /v1/cards?model=<model id>`: the open cards the dock may show, oldest first.
fn cards_route(
    stream: &mut TcpStream,
    server: &Server,
    label: &str,
    owner: bool,
    path_and_query: &str,
) {
    let Some(model) = query_param(path_and_query, "model") else {
        return openai_error(stream, 400, "`model` query parameter is required");
    };
    let row = match resolve_exposed(server, &model) {
        Ok(Some(r)) if server.reaches_row(label, owner, &r) => r,
        Ok(_) => return openai_error(stream, 404, &no_session_said(&model)),
        Err(why) => return openai_error(stream, 500, &why),
    };
    let identity = format!("{IDENTITY_PREFIX}:cards");
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    let mut cards = dock_cards(
        &server.seat_names,
        &row.session_id,
        &live.open,
        &live.secrets,
    );
    live.detach();
    // A mode confirmation is not an open decision - the daemon poses it as its own frame, in
    // front of a terminal's head only - so the dock's copy comes from this server's record of the
    // ask it made, not from the session.
    if let Some(ask) = server.consent_on(&row.session_id) {
        cards.push(consent_json(&ask));
    }
    reply::json(stream, 200, None, &json!({ "cards": cards }));
}

fn no_session_said(model: &str) -> String {
    format!(
        "no exposed session `{model}`; `GET /v1/models` lists the sessions with \
         `/remote-control on`"
    )
}

/// How long the tool route waits for the daemon's rows before it says the daemon did not answer.
const ROWS_PATIENCE: Duration = Duration::from_secs(10);

/// `GET /v1/sessions/{model}/tool/{call_id}`: the whole arguments and the whole output of one call
/// the fence only previewed. The owner gate covers the path, so this route is the owner's alone.
/// `full` is the honest answer about `output`: a spilled result whose file the store no longer
/// holds comes back as the row keeps it, with the size the seam names, and `full: false`.
fn tool_payload_route(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    call_id: &str,
    label: &str,
) {
    let row = match addressed(server, model) {
        Ok(row) => row,
        Err((404, why)) => return api_error(stream, 404, "no_session", &why),
        Err((status, why)) => return api_error(stream, status, "no_store", &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(live) => live,
        Err(why) => return api_error(stream, 502, "no_daemon", &why),
    };
    let snap = match read_rows(&mut live, &row.session_id) {
        Ok(snap) => snap,
        Err(why) => return api_error(stream, 502, "no_daemon", &why),
    };
    let Some(found) = find_call(&snap, call_id) else {
        return api_error(
            stream,
            404,
            "no_call",
            &format!("session `{model}` holds no tool call `{call_id}`"),
        );
    };
    // The row's payload IS the whole output unless it carries a seam, which is the only place a
    // spilled result says where the rest of itself went.
    let seam = found
        .payload
        .lines()
        .find_map(letibot_transcript::seam::Seam::parse);
    let stored = seam.as_ref().and_then(|s| spilled_bytes(&row, &s.hash));
    let (output, full) = match &stored {
        Some(bytes) => (String::from_utf8_lossy(bytes).into_owned(), true),
        // The locator outlived the file - evicted, or spilled on a box this one cannot see. What
        // the row kept is all this route can hand over, and it says so.
        None if seam.is_some() => (found.payload.clone(), false),
        None => (found.payload.clone(), true),
    };
    let output_bytes = match &stored {
        Some(bytes) => bytes.len(),
        None => seam
            .as_ref()
            .map(|s| whole_bytes_of(&found.payload, s))
            .unwrap_or(found.payload.len()),
    };
    // Whole by definition here, so no bound is applied: the arguments are parsed when they are
    // JSON and handed over as text when the model sent something that was not.
    let args = if found.args.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str::<Value>(&found.args)
            .unwrap_or_else(|_| Value::String(found.args.clone()))
    };
    let mut body = json!({
        "version": 1,
        "id": call_id,
        "name": found.name,
        // A call's own row carries no target. The turn in view does, and a call older than that
        // has none anywhere the rows hold.
        "target": call_target(&snap, call_id),
        "outcome": outcome_word(&found.outcome),
        "args": args,
        "args_bytes": found.args.len() as u64,
        "args_truncated": false,
        "output": output,
        "output_bytes": output_bytes as u64,
        "full": full,
    });
    if let Some(seam) = &seam {
        body["spill"] = json!(seam.hash);
    }
    reply::json(stream, 200, None, &body);
}

/// `GET /v1/sessions/{model}/media/{id}`: the bytes one `letibot-media` fence named. The owner gate
/// covers the path, so they are the owner's alone. The id is re-derived from the session's own rows
/// rather than looked up in a table, which is what makes another session's id simply not here; a
/// file is answered only from inside the session's workspace, and only up to the cap `media` names.
fn media_route(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    media_id: &str,
    req: &crate::browser::http::Request,
    label: &str,
) {
    let row = match addressed(server, model) {
        Ok(row) => row,
        Err((404, why)) => return api_error(stream, 404, "no_session", &why),
        Err((status, why)) => return api_error(stream, status, "no_store", &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(live) => live,
        Err(why) => return api_error(stream, 502, "no_daemon", &why),
    };
    let snap = match read_rows(&mut live, &row.session_id) {
        Ok(snap) => snap,
        Err(why) => return api_error(stream, 502, "no_daemon", &why),
    };
    let workspace = Path::new(&row.workspace);
    let Some(item) = media::find(&snap, &row.session_id, media_id, workspace) else {
        return api_error(
            stream,
            404,
            "no_media",
            &format!("session `{model}` holds no media `{media_id}`"),
        );
    };
    // An item whose bytes are a blob is the blob route's answer: Range, ETag and the cache.
    if let media::Source::Blob(id) = &item.source {
        let named = blobs::Named {
            mime: Some(item.mime.clone()),
            name: Some(item.name.clone()),
            ..blobs::named(&snap, id).unwrap_or_default()
        };
        return blobs::answer(stream, id, &named, &blob_ask(req));
    }
    if req.method == "HEAD" {
        return openai_error(stream, 405, "HEAD is answered for a blob item only");
    }
    match media::read(&item, workspace) {
        Ok(bytes) => reply::file(stream, 200, &item.mime, Some(&item.name), &bytes),
        Err(why) => {
            let (status, code) = why.status();
            api_error(stream, status, code, &why.message())
        }
    }
}

fn blob_ask(req: &crate::browser::http::Request) -> blobs::Ask<'_> {
    blobs::Ask {
        head_only: req.method == "HEAD",
        range: req.header("range"),
        if_none_match: req.header("if-none-match"),
    }
}

/// `GET`/`HEAD /v1/sessions/{model}/blobs/{id}`: one blob the session's rows name, streamed from the
/// box's store. An id no row of this session names is not here, whoever else holds it.
fn blob_route(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    id: &str,
    req: &crate::browser::http::Request,
    label: &str,
) {
    if !letibot_transcript::blob::is_blob_id(id) {
        return api_error(stream, 404, "no_media", &format!("`{id}` is not a blob id"));
    }
    let row = match addressed(server, model) {
        Ok(row) => row,
        Err((404, why)) => return api_error(stream, 404, "no_session", &why),
        Err((status, why)) => return api_error(stream, status, "no_store", &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(live) => live,
        Err(why) => return api_error(stream, 502, "no_daemon", &why),
    };
    let snap = match read_rows(&mut live, &row.session_id) {
        Ok(snap) => snap,
        Err(why) => return api_error(stream, 502, "no_daemon", &why),
    };
    let Some(named) = blobs::named(&snap, id) else {
        return api_error(
            stream,
            404,
            "no_media",
            &format!("session `{model}` names no blob `{id}`"),
        );
    };
    blobs::answer(stream, id, &named, &blob_ask(req));
}

/// `POST /v1/sessions/{model}/blobs`: the raw body into the box's store, for a prompt to name by
/// id. Answers the id, the sniffed mime, the size and the kind.
fn blob_upload_route(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    req: &crate::browser::http::Request,
) {
    let row = match addressed(server, model) {
        Ok(row) => row,
        Err((404, why)) => return api_error(stream, 404, "no_session", &why),
        Err((status, why)) => return api_error(stream, status, "no_store", &why),
    };
    if req.body.is_empty() {
        return api_error(stream, 400, "empty_body", "an upload needs a body");
    }
    match blobs::put(&row.session_id, req.header("x-filename"), &req.body) {
        Ok(v) => reply::json(stream, 201, None, &v),
        Err(why) => api_error(stream, 500, "no_store", &why),
    }
}

/// Ask this head's daemon for the session's rows and wait for the answer on the same feed the pump
/// forwards. The rows, not the live events, are where a call's payload and arguments are kept.
fn read_rows(live: &mut Live, session: &str) -> Result<Snapshot, String> {
    let unread =
        || format!("the daemon did not answer the read of {session}'s rows in {ROWS_PATIENCE:?}");
    live.client
        .peek(session, PeekShape::Rows)
        .map_err(|e| format!("asking for the rows of {session}: {e}"))?;
    let until = Instant::now() + ROWS_PATIENCE;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(unread());
        }
        match live.rx.recv_timeout(left) {
            Ok(Inbound::Frame(ServerFrame::Peeked {
                session_id,
                snapshot,
                ..
            })) if session_id == session => {
                return snapshot
                    .map(|snap| *snap)
                    .ok_or_else(|| "the daemon answered the read with no rows".to_string());
            }
            Ok(Inbound::Frame(ServerFrame::Rejected { reason, .. })) => {
                return Err(format!("the daemon refused the read: {reason}"));
            }
            Ok(Inbound::Frame(ServerFrame::Bye { reason })) => {
                return Err(format!("the daemon went away: {reason}"));
            }
            // Events and acks are on this feed too; the read is still due before the patience ends.
            Ok(_) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("the head's event feed stopped".into());
            }
            Err(RecvTimeoutError::Timeout) => return Err(unread()),
        }
    }
}

/// One tool call as the session's own rows hold it.
struct FoundCall {
    name: String,
    outcome: ToolOutcome,
    /// The arguments exactly as the model sent them, from the assistant's row.
    args: String,
    /// What the row kept: the whole output, or the seam of one that spilled.
    payload: String,
}

/// Find one call in the session's rows: the arguments on the assistant's row, the payload on the
/// call's own. Scoping the search to these rows is what makes another session's `call_id` simply
/// not here, rather than a hit on somebody else's output.
fn find_call(snap: &Snapshot, call_id: &str) -> Option<FoundCall> {
    let mut args = String::new();
    for row in snap.items.iter().filter_map(|item| item.item.as_ref()) {
        match row {
            TranscriptItem::Assistant { tool_calls, .. } => {
                for call in tool_calls.iter().filter(|c| c.id == call_id) {
                    args = call.arguments.clone();
                }
            }
            TranscriptItem::ToolResult {
                call_id: mine,
                name,
                outcome,
                payload,
                ..
            } if mine.as_str() == call_id => {
                return Some(FoundCall {
                    name: name.clone(),
                    outcome: outcome.clone(),
                    args,
                    payload: payload.clone(),
                });
            }
            _ => {}
        }
    }
    None
}

/// The target the daemon named for a call. Its own row does not carry one; the turn in view does.
fn call_target(snap: &Snapshot, call_id: &str) -> String {
    snap.turn
        .as_ref()
        .and_then(|turn| turn.calls.iter().find(|call| call.call_id == call_id))
        .map(|call| call.target.trim().to_string())
        .unwrap_or_default()
}

/// What the whole output weighed when the row kept only a seam of it: the head in front of the
/// seam line, the middle the seam names, and the tail that follows it.
fn whole_bytes_of(payload: &str, seam: &letibot_transcript::seam::Seam) -> usize {
    let line = seam.render();
    let tail = match payload.find(&line) {
        Some(at) => payload.len().saturating_sub(at + line.len() + 1),
        None => payload.len().saturating_sub(seam.offset),
    };
    seam.offset + seam.bytes + tail
}

/// Read one spilled output: a blob id from the box's blob store, a 16-hex hash from the project's
/// spill directory - `<data>/spills/<project key>`, with the older per-session directory beside it.
/// Both stores refuse a name that is not a hash, so nothing in a payload can point out of them.
fn spilled_bytes(row: &Exposed, hash: &str) -> Option<Vec<u8>> {
    use letibot_tools::spill::{BlobSpill, DirStore, SPILLS_DIR, content_hash};
    let data = letibot_paths::data_dir()?;
    let root = data.join(SPILLS_DIR);
    let project = letibot_tools::notes_repo::project_key(Path::new(&row.workspace));
    let legacy = DirStore::new(root.join(project), None)
        .with_legacy(root.join(content_hash(row.session_id.as_bytes())));
    let store =
        BlobSpill::new(letibot_blob::Store::open(data.join(letibot_blob::DIR))).with_legacy(legacy);
    letibot_tools::SpillStore::get(&store, hash, None).ok()
}

// ---------------------------------------------------------------------------
// A chat's window on a session's children and on its todo board.
// ---------------------------------------------------------------------------

/// What a path under `/v1/sessions/` asks for beyond the routes above it. A model id, a child id
/// and each tail are one segment, so anything deeper is no route here.
enum Deep<'a> {
    Children,
    Child(&'a str),
    Todos,
}

/// `PATH_SESSIONS/<model id>/…` for the children routes and the board. The two-segment tail is
/// `children/<child id>/transcript`; a child id is one segment.
fn session_deep_path(path: &str) -> Option<(&str, Deep<'_>)> {
    let rest = path.strip_prefix(PATH_SESSIONS)?.strip_prefix('/')?;
    let (model, tail) = rest.split_once('/')?;
    if model.is_empty() || model.contains('/') {
        return None;
    }
    if tail == SESSION_CHILDREN_TAIL {
        return Some((model, Deep::Children));
    }
    if tail == SESSION_TODOS_TAIL {
        return Some((model, Deep::Todos));
    }
    // `children/<child id>/transcript`: the child id is the one segment between the two.
    let rest = tail
        .strip_prefix(SESSION_CHILDREN_TAIL)?
        .strip_prefix('/')?;
    let (child, last) = rest.rsplit_once('/')?;
    if last == CHILD_TRANSCRIPT_TAIL && !child.is_empty() && !child.contains('/') {
        return Some((model, Deep::Child(child)));
    }
    None
}

/// The daemon's own session list for the session a chat addressed: the same `Hello` the TUI's
/// subagent pane folds, so a chat and a head cannot disagree about who is whose child. A session
/// the store holds and no daemon answers for has no list to read.
fn session_briefs(model: &str, row: &Target) -> Result<Vec<SessionBrief>, (u16, String)> {
    let socket = row.socket.as_ref().ok_or_else(|| {
        (
            502u16,
            format!("`{model}` has no daemon standing, so its children cannot be read"),
        )
    })?;
    probe_session(socket, &row.session_id)
        .map(|(briefs, _)| briefs)
        .map_err(|why| (502, why))
}

/// `GET /v1/sessions/{model}/children`: the subagents this session spawned, as the subagent pane
/// lists them - the pane's own `is_child_of` rule over the same list it folds, so a fork, a
/// shadow and a queue review are not children here either.
fn session_children_route(stream: &mut TcpStream, server: &Server, model: &str) {
    let row = match target(server, model) {
        Ok(row) => row,
        Err((status, why)) => return api_error(stream, status, "no_session", &why),
    };
    let briefs = match session_briefs(model, &row) {
        Ok(briefs) => briefs,
        Err((status, why)) => return api_error(stream, status, "no_daemon", &why),
    };
    let children: Vec<Value> = briefs
        .iter()
        .filter(|b| b.is_child_of(&row.session_id))
        .map(child_json)
        .collect();
    reply::json(stream, 200, None, &json!({ "children": children }));
}

/// One child as the pane's row reads it: the name it draws (the short id until it is titled), the
/// state its mark is made of, what answers it, when it started, and the line the pane's subtitle
/// is - the first line of its last answer, empty while it has said none.
fn child_json(b: &SessionBrief) -> Value {
    let title = if b.title.trim().is_empty() {
        letibot_sessionlog::registry::short_id(&b.session_id)
    } else {
        b.title.clone()
    };
    let preview = match &b.stored_end {
        Some(StoredEnd::Answered { first_line }) if !b.status.running => {
            bound_chars(first_line, CHILD_PREVIEW_CHARS).0
        }
        _ => String::new(),
    };
    let mut out = json!({
        "id": b.session_id,
        "title": title,
        "state": child_state(b),
        "model": if b.status.model.is_empty() {
            b.wiring.model.clone()
        } else {
            b.status.model.clone()
        },
        "started_ms": b.created_ms,
        "last_message_preview": preview,
    });
    if let Some(n) = b.context_tokens {
        out["context_tokens"] = json!(n);
    }
    out
}

/// The state word, by the pane's own rule: a turn generating now is `running`, a stored
/// conversation that ends on its answer is `done`, one cut mid-turn and not live is
/// `stopped mid-turn`. Where the pane leaves the mark blank this says what the blank means, in the
/// two words `GET /v1/sessions` already uses for the same pair of facts.
fn child_state(b: &SessionBrief) -> &'static str {
    if b.status.running {
        return "running";
    }
    match (&b.stored_end, b.live) {
        (Some(StoredEnd::Answered { .. }), _) => "done",
        (_, true) => "idle",
        (Some(StoredEnd::MidTurn), false) => "stopped mid-turn",
        (None, false) => "stopped",
    }
}

/// `GET /v1/sessions/{model}/children/{child}/transcript?limit=&before=&reasoning=1`: a read-only
/// page of one child's rows. The rows come from the daemon's own read (`Peek` with
/// [`PeekShape::Rows`], which answers a child this daemon holds from its hub and one it does not
/// from the store), so a chat reads the same rows a head's pane draws.
fn child_transcript_route(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    child: &str,
    path: &str,
    label: &str,
) {
    let row = match target(server, model) {
        Ok(row) => row,
        Err((status, why)) => return api_error(stream, status, "no_session", &why),
    };
    let briefs = match session_briefs(model, &row) {
        Ok(briefs) => briefs,
        Err((status, why)) => return api_error(stream, status, "no_daemon", &why),
    };
    if !briefs
        .iter()
        .any(|b| b.session_id == child && b.is_child_of(&row.session_id))
    {
        return api_error(
            stream,
            404,
            "no_child",
            &format!(
                "`{child}` is not a child of `{model}`; `GET /v1/sessions/{model}/children` lists \
                 the ones this session may read"
            ),
        );
    }
    let Some(socket) = row.socket else {
        return api_error(
            stream,
            502,
            "no_daemon",
            &format!("`{model}` has no daemon standing, so its children cannot be read"),
        );
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&socket, &row.session_id, &identity) {
        Ok(live) => live,
        Err(why) => return api_error(stream, 502, "no_daemon", &why),
    };
    let snap = match read_rows(&mut live, child) {
        Ok(snap) => snap,
        Err(why) => {
            live.detach();
            return api_error(stream, 502, "no_daemon", &why);
        }
    };
    live.detach();
    let page = child_page(
        child,
        &snap,
        query_usize(path, "before"),
        query_usize(path, "limit")
            .unwrap_or(CHILD_PAGE_DEFAULT)
            .clamp(1, CHILD_PAGE_MAX),
        query_flag(path, "reasoning"),
        &server.seat_names,
    );
    reply::json(stream, 200, None, &page);
}

/// One page of a child's conversation, newest `limit` rows below `before`, in transcript order.
/// Each row is rendered the way the completion stream renders it: the model's words as text and a
/// call as one [`tool_block`] fence, with the arguments the assistant's row carries and the size
/// the seam names. `next_before` is the cursor: ask with it and the next page ends one row older.
fn child_page(
    child: &str,
    snap: &Snapshot,
    before: Option<usize>,
    limit: usize,
    reasoning: bool,
    names: &SeatNames,
) -> Value {
    let total = snap.items.len();
    let end = before.unwrap_or(total).min(total);
    let start = end.saturating_sub(limit);
    // The arguments live on the assistant's row and nowhere else, so they are collected over the
    // whole conversation: a page that opens on a tool result still says what was called with.
    let mut facts: HashMap<String, ToolFacts> = HashMap::new();
    for item in &snap.items {
        if let Some(TranscriptItem::Assistant { tool_calls, .. }) = &item.item {
            for call in tool_calls {
                facts.entry(call.id.clone()).or_default().args = call.arguments.clone();
            }
        }
    }
    let rows: Vec<Value> = snap
        .items
        .iter()
        .enumerate()
        .skip(start)
        .take(end - start)
        .filter_map(|(i, item)| child_row_json(i as u64, item, snap, &facts, reasoning))
        .collect();
    let mut out = json!({
        "child": child,
        "rows": rows,
        "total": total,
        "dropped": snap.items_dropped,
        "next_before": if start > 0 { json!(start) } else { Value::Null },
    });
    // A live child's cards are its own to answer and belong beside the rows that wait on them; a
    // stored one has none, and an empty list would read as a fact it is not.
    let cards = dock_cards(names, child, &snap.open_decisions, &snap.open_secrets);
    if !cards.is_empty() {
        out["open_cards"] = Value::Array(cards);
    }
    out
}

/// One row of a child's page, in the completion stream's shapes. What the stream does not render
/// (a system row, an offer, a segment mark) is not a row here either. `i` is the row's place in
/// the transcript, so a skipped kind is a hole the cursor walks over, never a renumbering.
fn child_row_json(
    i: u64,
    item: &SnapshotItem,
    snap: &Snapshot,
    facts: &HashMap<String, ToolFacts>,
    reasoning: bool,
) -> Option<Value> {
    let mut row = match item.item.as_ref()? {
        TranscriptItem::User { parts, speaker } => json!({
            "kind": "user",
            "speaker": speaker.as_str(),
            "text": bound_chars(&parts_text(parts), CHILD_TEXT_LIMIT).0,
        }),
        TranscriptItem::Notice { kind, text, .. } => json!({
            "kind": "notice",
            "of": kind.word(),
            "text": bound_chars(text, CHILD_TEXT_LIMIT).0,
        }),
        TranscriptItem::Reasoning { text, .. } if reasoning => json!({
            "kind": "reasoning",
            "text": bound_chars(text, CHILD_TEXT_LIMIT).0,
        }),
        TranscriptItem::Assistant {
            text,
            tool_calls,
            truncated,
        } => {
            let mut row = json!({
                "kind": "assistant",
                "text": bound_chars(text, CHILD_TEXT_LIMIT).0,
                "truncated": truncated,
            });
            if !tool_calls.is_empty() {
                row["calls"] = Value::Array(
                    tool_calls
                        .iter()
                        .map(|c| json!({ "id": c.id, "name": c.name }))
                        .collect(),
                );
            }
            row
        }
        TranscriptItem::ToolResult {
            call_id,
            name,
            outcome,
            payload,
            edits,
            ran_ms,
            ..
        } => {
            let facts = call_facts(call_id, payload, facts).timed(*ran_ms, item.ts);
            json!({
                "kind": "tool",
                "call_id": call_id,
                // The same builder the live stream and the history replay go through: a child's
                // call cannot draw differently from the parent's own.
                "block": tool_fence(
                    call_id,
                    name,
                    &call_target(snap, call_id),
                    outcome,
                    payload,
                    edits,
                    &facts,
                )
                .0,
            })
        }
        _ => return None,
    };
    let later = snap.items.iter().skip(i as usize + 1);
    if let Some(card) = item
        .item
        .as_ref()
        .and_then(|it| offer_json(it, later.filter_map(|l| l.item.as_ref())))
    {
        row["offer"] = card;
    }
    row["i"] = json!(i);
    // Zero is *no clock on this row*, the same rule `rows::row` follows: a wall clock of 1970 is a
    // lie a chat would draw as a time.
    if item.ts > 0 {
        row["ts"] = json!(item.ts);
    }
    Some(row)
}

/// What one call's fence needs beyond its row: the arguments from the assistant's row, and - for
/// a result that spilled and whose row is a seam of it - the size the seam names and its locator.
/// The seam is read by `stored_facts`, the same reading the history replay makes of the same row.
fn call_facts(call_id: &str, payload: &str, facts: &HashMap<String, ToolFacts>) -> ToolFacts {
    let mut facts = facts.get(call_id).cloned().unwrap_or_default();
    if facts.full_bytes.is_none() {
        let seam = stored_facts("", payload);
        facts.full_bytes = seam.full_bytes;
        facts.spill = seam.spill;
    }
    facts
}

/// The text of a user row: its text parts, joined. A picture is not text and is not handed over
/// here - the row's `text` is what a reader of the conversation asked for.
fn parts_text(parts: &[UserPart]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            UserPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One `?key=value` of the request's own query, as a number when it is one.
fn query_usize(path: &str, key: &str) -> Option<usize> {
    query_param(path, key).and_then(|v| v.trim().parse().ok())
}

/// Whether `?key` is on the query at all, or on it with a truthy value: a chat sends
/// `?reasoning=1`, a person typing the URL may send it bare.
fn query_flag(path: &str, key: &str) -> bool {
    match query_param(path, key) {
        None => false,
        Some(v) => matches!(v.trim(), "" | "1" | "true"),
    }
}

/// `GET /v1/sessions/{model}/todos`: the session's board as its pane draws it - the daemon's own
/// bootstrap read (`ListTodos`), the same one Ctrl-T takes, and the same words for state and
/// author.
fn board_read_route(stream: &mut TcpStream, server: &Server, model: &str, label: &str) {
    let mut live = match open_board_session(stream, server, model, label) {
        Some(live) => live,
        None => return,
    };
    let answer = read_board(&mut live);
    live.detach();
    match answer {
        Ok(rows) => {
            let todos: Vec<Value> = rows.iter().map(board_row_json).collect();
            reply::json(stream, 200, None, &json!({ "todos": todos }));
        }
        Err(why) => api_error(stream, 502, "no_daemon", &why),
    }
}

/// One board row as the pane reads it. `when` - a head's own timer on a row - is not carried: a
/// chat acts on a row's words and state, and `needs` is the edge that means something to it.
fn board_row_json(e: &TodoEntry) -> Value {
    json!({
        "content": e.content,
        "status": e.status,
        "by": e.by,
        "needs": e.needs,
    })
}

/// `POST /v1/sessions/{model}/todos {"content","status"?}`: the person's own row on the session's
/// board. `SetOperatorTodos` replaces the operator's half wholesale - the frame the TUI's board
/// sends - so the rows already there are read first and handed back with the new one appended.
fn board_add_row_route(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    label: &str,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let content = match row_words(&v) {
        Ok(content) => content,
        Err(why) => return api_error(stream, 400, "no_content", &why),
    };
    let status = match row_status(&v) {
        Ok(status) => status,
        Err(why) => return api_error(stream, 400, "bad_status", &why),
    };
    let mut live = match open_board_session(stream, server, model, label) {
        Some(live) => live,
        None => return,
    };
    let answer = add_operator_row(&mut live, content.clone(), status);
    live.detach();
    match answer {
        Ok(()) => accepted_row(stream, &content, status),
        Err((status, code, why)) => api_error(stream, status, &code, &why),
    }
}

/// `PATCH /v1/sessions/{model}/todos {"content","status"}`: the state of the person's own row.
/// A row another author wrote is not this door's to move: the daemon has a separate half of the
/// frame for that (`moved`), and the TUI is where a person moves a model's row.
fn board_move_row_route(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    label: &str,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return openai_error(stream, 400, &why),
    };
    let content = match row_words(&v) {
        Ok(content) => content,
        Err(why) => return api_error(stream, 400, "no_content", &why),
    };
    let status = match row_status(&v) {
        Ok(status) => status,
        Err(why) => return api_error(stream, 400, "bad_status", &why),
    };
    let mut live = match open_board_session(stream, server, model, label) {
        Some(live) => live,
        None => return,
    };
    let answer = move_operator_row(&mut live, &content, status);
    live.detach();
    match answer {
        Ok(()) => accepted_row(stream, &content, status),
        Err((status, code, why)) => api_error(stream, status, &code, &why),
    }
}

/// The row went: `202`, because the frame is queued behind whatever the session is doing, and
/// `GET …/todos` is where it is read back. Echoing the row is the answer's whole content.
fn accepted_row(stream: &mut TcpStream, content: &str, status: TodoStatus) {
    reply::json(
        stream,
        202,
        None,
        &json!({
            "accepted": true,
            "content": content,
            "status": status,
            "by": "operator",
        }),
    );
}

/// The new row on the operator's half, and the half written back whole.
fn add_operator_row(
    live: &mut Live,
    content: String,
    status: TodoStatus,
) -> Result<(), (u16, String, String)> {
    let rows = read_board(live).map_err(|why| (502, "no_daemon".into(), why))?;
    if rows.iter().any(|e| e.content == content) {
        return Err((
            409,
            "already_there".into(),
            "the board already holds a row with those exact words: its words are its key, so one \
             row cannot be said twice"
                .into(),
        ));
    }
    let mut items: Vec<TodoEntry> = rows
        .into_iter()
        .filter(|e| e.by == TodoBy::Operator)
        .collect();
    items.push(TodoEntry {
        content,
        status,
        by: TodoBy::Operator,
        when: None,
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    });
    write_board(live, items)
}

/// The state moved on the one row with those words, when the person wrote it.
fn move_operator_row(
    live: &mut Live,
    content: &str,
    status: TodoStatus,
) -> Result<(), (u16, String, String)> {
    let rows = read_board(live).map_err(|why| (502, "no_daemon".into(), why))?;
    let author = match rows.iter().find(|e| e.content == content) {
        Some(row) => row.by.clone(),
        None => {
            return Err((
                404,
                "no_row".into(),
                "the board holds no row with those exact words: `GET …/todos` lists the ones it \
                 does"
                    .into(),
            ));
        }
    };
    if author != TodoBy::Operator {
        return Err((
            403,
            "not_yours".into(),
            format!(
                "that row was written by `{}`: only a row `by: \"operator\"` is moved from here",
                author_word(&author)
            ),
        ));
    }
    let mut items: Vec<TodoEntry> = rows
        .into_iter()
        .filter(|e| e.by == TodoBy::Operator)
        .collect();
    for row in &mut items {
        if row.content == content {
            row.status = status;
        }
    }
    write_board(live, items)
}

/// Attach to the session a chat addressed, for a route that reads or writes its board: the same
/// `target` gate the status routes stand behind. `None` means the answer is already on the wire.
fn open_board_session(
    stream: &mut TcpStream,
    server: &Server,
    model: &str,
    label: &str,
) -> Option<Live> {
    let row = match target(server, model) {
        Ok(row) => row,
        Err((status, why)) => {
            api_error(stream, status, "no_session", &why);
            return None;
        }
    };
    let Some(socket) = row.socket else {
        api_error(
            stream,
            502,
            "no_daemon",
            &format!("`{model}` has no daemon standing, so its board cannot be read"),
        );
        return None;
    };
    let identity = head_identity(label);
    match attach_live(&socket, &row.session_id, &identity) {
        Ok(live) => Some(live),
        Err(why) => {
            api_error(stream, 502, "no_daemon", &why);
            None
        }
    }
}

/// The board as `ListTodos` answers it. The daemon answers for the connection's own session and
/// names it back, which is the only check that this is the board that was asked for.
fn read_board(live: &mut Live) -> Result<Vec<TodoEntry>, String> {
    live.client
        .list_todos()
        .map_err(|e| format!("asking for the board: {e}"))?;
    let until = Instant::now() + BOARD_PATIENCE;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "the daemon did not answer the board read in {BOARD_PATIENCE:?}"
            ));
        }
        match live.rx.recv_timeout(left) {
            Ok(Inbound::Frame(ServerFrame::Todos {
                session_id, todos, ..
            })) if session_id == live.session => return Ok(todos),
            Ok(Inbound::Frame(ServerFrame::Rejected { reason, .. })) => {
                return Err(format!("the daemon refused the board read: {reason}"));
            }
            Ok(_) => continue,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("the daemon went away mid-read".into());
            }
        }
    }
}

/// Hand the operator's half of the board to the daemon and wait for its answer to THIS frame. The
/// row is queued, not applied: `202` is the honest code, and `GET …/todos` reads it back.
fn write_board(live: &mut Live, items: Vec<TodoEntry>) -> Result<(), (u16, String, String)> {
    let req = live
        .client
        .set_operator_todos(0, items, Vec::new())
        .map_err(|e| {
            (
                502,
                "no_daemon".to_string(),
                format!("sending the row: {e}"),
            )
        })?;
    let until = Instant::now() + BOARD_PATIENCE;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err((
                504,
                "no_answer".to_string(),
                format!(
                    "the session did not answer the board write within {BOARD_PATIENCE:?}; the \
                     frame was sent once and may still apply"
                ),
            ));
        }
        match live.rx.recv_timeout(left) {
            Ok(Inbound::Frame(ServerFrame::Accepted {
                client_request_id, ..
            })) if client_request_id == req => return Ok(()),
            Ok(Inbound::Frame(ServerFrame::Rejected {
                client_request_id,
                reason,
                ..
            })) if client_request_id == req => {
                return Err((
                    502,
                    "refused".to_string(),
                    format!("the daemon refused the row: {reason}"),
                ));
            }
            Ok(_) => continue,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err((
                    502,
                    "no_daemon".to_string(),
                    "the daemon went away mid-write".into(),
                ));
            }
        }
    }
}

/// The row's words: required, trimmed, and inside the board's own bound. Its own sentence says
/// which of the three it failed, because a chat reads the message and not the code.
fn row_words(v: &Value) -> Result<String, String> {
    let raw = match v.get("content") {
        Some(Value::String(text)) => text,
        Some(_) => return Err("`content` is a string of the row's words".into()),
        None => return Err("the body names no `content`: a row is its words".into()),
    };
    let text = raw.trim();
    if text.is_empty() {
        return Err("`content` is empty: a row of no words is no row".into());
    }
    if text.len() > letibot_sessionlog::event::TODO_ROW_MAX_BYTES {
        return Err(format!(
            "`content` is {} bytes; the board keeps a row of at most {}",
            text.len(),
            letibot_sessionlog::event::TODO_ROW_MAX_BYTES
        ));
    }
    Ok(text.to_string())
}

/// The status the body asked for, or the sentence naming the five words the board keeps.
fn row_status(v: &Value) -> Result<TodoStatus, String> {
    match v.get("status") {
        None | Some(Value::Null) => Ok(TodoStatus::Pending),
        Some(Value::String(word)) => parse_status(word),
        Some(_) => {
            Err("`status` is a word: pending, in_progress, completed, postponed, cancelled".into())
        }
    }
}

fn parse_status(word: &str) -> Result<TodoStatus, String> {
    let status = match word.trim() {
        "pending" => TodoStatus::Pending,
        "in_progress" => TodoStatus::InProgress,
        "completed" => TodoStatus::Completed,
        "postponed" => TodoStatus::Postponed,
        "cancelled" => TodoStatus::Cancelled,
        _ => {
            return Err(format!(
                "`{word}` is not a state the board keeps: pending, in_progress, completed, \
                 postponed, cancelled"
            ));
        }
    };
    Ok(status)
}

/// Who wrote a row, in the words the answer uses: `by` is the wire's own word for the author.
fn author_word(by: &TodoBy) -> String {
    serde_json::to_value(by)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "someone else".to_string())
}

/// The cards a LibreChat dock may show and answer: this session's own and the board
/// questions relayed here, oldest first. A child's card and a peer's stay out. The value asks open
/// now are on the same list, in the same order by when they were raised.
fn dock_cards(
    names: &SeatNames,
    session: &str,
    open: &[OpenDecision],
    secrets: &[OpenSecretAsk],
) -> Vec<Value> {
    let mut cards = cards_json(names, session, open);
    cards.extend(secrets.iter().map(value_card_json));
    cards.sort_by_key(|c| c["created_ms"].as_u64().unwrap_or_default());
    cards
}

/// One value ask as a dock row: the card shape, `masked`, and no value - head-api holds no
/// copy of one. `kind` is `sudo` or `secret`; `text`, the unmasked plain value, is a dock kind
/// there is no ask for here, so `masked` is never said to be false.
fn value_card_json(s: &OpenSecretAsk) -> Value {
    let kind = value_kind(s);
    let mut v = serde_json::Map::new();
    v.insert("req_id".into(), json!(s.req_id));
    v.insert("kind".into(), json!(kind));
    v.insert("masked".into(), json!(true));
    v.insert("title".into(), json!(value_title(kind)));
    v.insert("body".into(), json!(value_body(s)));
    v.insert("choices".into(), json!([]));
    v.insert("free_reply".into(), json!(false));
    v.insert("created_ms".into(), json!(s.asked_ms));
    v.insert("deadline_ms".into(), json!(s.deadline_ms));
    v.insert("waiting".into(), json!(s.waiting));
    if let Some(key) = &s.key {
        v.insert("key".into(), json!(key));
    }
    if let Some(keep_ms) = s.keep_ms {
        v.insert("keep_ms".into(), json!(keep_ms));
    }
    if !s.host.trim().is_empty() {
        v.insert("host".into(), json!(s.host.trim()));
    }
    if !s.for_what.trim().is_empty() {
        v.insert("for_what".into(), json!(s.for_what.trim()));
    }
    v.insert("owner".into(), json!("session"));
    Value::Object(v)
}

/// The dock's decision cards - this session's own and the board questions relayed here, oldest
/// first. The value asks are added by [`dock_cards`], which is what the route answers with.
fn cards_json(names: &SeatNames, session: &str, open: &[OpenDecision]) -> Vec<Value> {
    let mut shown: Vec<&OpenDecision> = open
        .iter()
        .filter(|d| owner_of(names, session, &d.req_id, d.subagent.as_ref()).the_dock_shows())
        .collect();
    shown.sort_by_key(|d| d.asked_ts);
    shown
        .into_iter()
        .map(|d| card_json(names, d, session))
        .collect()
}

fn card_json(names: &SeatNames, d: &OpenDecision, session: &str) -> Value {
    let question = d.kind == "question";
    let owner = owner_of(names, session, &d.req_id, d.subagent.as_ref());
    let own = matches!(owner, CardOwner::Session);
    let choices: Vec<Value> = if question {
        d.choices
            .iter()
            .enumerate()
            .map(|(i, c)| json!({ "index": i + 1, "label": c.trim() }))
            .collect()
    } else {
        d.options
            .iter()
            .enumerate()
            .filter(|(_, o)| own || !is_allow_always_parts(&o.option_id, &kind_word(o.kind)))
            .map(|(i, o)| {
                let mut choice = json!({ "index": i + 1, "label": o.label.trim() });
                if own && is_allow_always_parts(&o.option_id, &kind_word(o.kind)) {
                    choice["kind"] = json!("allow_always");
                    if let Some(rule) = default_rule(&o.label) {
                        choice["rule"] = json!(rule);
                    }
                }
                choice
            })
            .collect()
    };
    let mut v = serde_json::Map::new();
    v.insert("req_id".into(), json!(d.req_id));
    v.insert(
        "kind".into(),
        json!(if question { "question" } else { "permission" }),
    );
    v.insert("title".into(), json!(card_title(&owner, question)));
    v.insert("body".into(), json!(d.summary.trim()));
    v.insert("choices".into(), json!(choices));
    v.insert("free_reply".into(), json!(question));
    if matches!(owner, CardOwner::Board { .. }) {
        v.insert("allow_always_hidden".into(), json!(true));
    }
    v.insert("created_ms".into(), json!(d.asked_ts));
    if let Some(advice) = &d.advice {
        v.insert("advice".into(), advice_contract(advice).to_value());
    }
    let mut v = Value::Object(v);
    owner.add_to(&mut v);
    v
}

/// The oracle's verdict as a card carries it, in the fence and in the dock's list. Only present
/// when a verdict exists.
fn advice_contract(a: &ModelAdvice) -> letibot_wire::contract::Advice {
    letibot_wire::contract::Advice {
        consulted: a.consulted,
        would: a.would.clone(),
        by: a.by.clone(),
        basis: a.basis.trim().to_string(),
        cites: a.cites.clone(),
        unsure: a.unsure.clone(),
        latency_ms: a.latency_ms,
    }
}

/// The title the dock and the fence carry: a board question says whose it is, as the TUI heads it.
fn card_title(owner: &CardOwner, question: bool) -> String {
    match owner {
        CardOwner::Board { seat, .. } => format!("Board question from {seat}"),
        _ if question => "The session asks a question".into(),
        _ => "The session needs permission".into(),
    }
}

/// `POST /v1/cards/answer`: `{"model","req_id","choice":<1-based index>,"pattern"?}` or
/// `{"model","req_id","text":"..."}` (text only on a `free_reply` card). An own card and a
/// relayed board question both answer here, by the same `Answer` frame a TUI head sends; an own
/// `allow_always` carries the operator's glob, or the rung's default rule when none was typed. A
/// grant that outlives the call (`allow_session`, `allow_always`) and a typed glob are an owner
/// token's alone. The head declares whether the token is an owner's, so the daemon bounds the rest.
fn cards_answer_route(
    stream: &mut TcpStream,
    server: &Server,
    label: &str,
    token_owner: bool,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return card_error(stream, 400, &why),
    };
    let model = v
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let req_id = v
        .get("req_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if model.is_empty() || req_id.is_empty() {
        return card_error(stream, 400, "`model` and `req_id` are required");
    }
    let choice = v.get("choice").and_then(Value::as_i64);
    let text = v
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if choice.is_some() && text.is_some() {
        return card_error(stream, 400, "send `choice` or `text`, not both");
    }
    let pattern: Option<String> = match v.get("pattern") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.trim().to_string()),
        Some(_) => return card_error(stream, 400, "pattern_not_allowed"),
    };
    if !token_owner && pattern.as_deref().is_some_and(|p| !p.is_empty()) {
        return not_owner_answer(stream, "only an owner token may type a rule");
    }
    let row = match resolve_exposed(server, model) {
        Ok(Some(r)) if server.reaches_row(label, token_owner, &r) => r,
        Ok(Some(_)) => return card_error(stream, 404, &no_session_said(model)),
        Ok(None) => return card_expired(stream),
        Err(why) => return card_error(stream, 500, &why),
    };
    // A mode confirmation answers by `ModeConsent`, not by an `Answer` frame, and it is not
    // in the session's open decisions - the daemon never poses one in front of a `remote` head.
    if server
        .consent_on(&row.session_id)
        .is_some_and(|a| a.req_id == req_id)
    {
        // Confirming a mode change is an owner's act; refusing one is anyone's.
        if !token_owner && choice == Some(1) {
            return not_owner_answer(stream, "only an owner token may confirm a mode change");
        }
        return consent_answer(stream, server, &row, label, req_id, choice, text);
    }
    let identity = head_identity(label);
    let mut live = match attach_live_as(&row.socket, &row.session_id, &identity, token_owner) {
        Ok(l) => l,
        Err(why) => return card_error(stream, 502, &why),
    };
    let found = live.open.iter().find_map(|d| {
        if d.req_id != req_id {
            return None;
        }
        let owner = owner_of(
            &server.seat_names,
            &row.session_id,
            &d.req_id,
            d.subagent.as_ref(),
        );
        owner.the_dock_shows().then_some((d, owner))
    });
    let Some((d, owner)) = found else {
        let value_card = live.secrets.iter().any(|s| s.req_id == req_id);
        live.detach();
        // A value card is answered only at `/v1/cards/secret`. An option number is not a
        // password, and the two routes must not be confusable by a client that got it wrong.
        if value_card {
            return card_error(stream, 400, "use_secret_route");
        }
        return card_expired(stream);
    };
    let follow = owner.streams_into_chat() && live.turn_in_flight;
    let answered: Result<(), (u16, String)> = if d.kind == "question" {
        if pattern.is_some() {
            Err((400, "pattern_not_allowed".into()))
        } else {
            match (choice, text) {
                (Some(n), _) if n >= 1 && (n as usize) <= d.choices.len() => live
                    .client
                    .answer_question(req_id, QuestionAnswer::choosing(n as usize - 1))
                    .map(|_| ())
                    .map_err(|e| (502, format!("could not answer the card: {e}"))),
                (Some(_), _) => Err((400, "choice out of range".into())),
                (None, Some(t)) => live
                    .client
                    .answer_question(req_id, QuestionAnswer::free(t))
                    .map(|_| ())
                    .map_err(|e| (502, format!("could not answer the card: {e}"))),
                (None, None) => Err((400, "`choice` or `text` is required".into())),
            }
        }
    } else {
        // This card's owner was already resolved to find it; deriving it again would
        // look the seat up a second time for the same answer.
        let own = matches!(owner, CardOwner::Session);
        match (choice, text) {
            (Some(n), _) if n >= 1 && (n as usize) <= d.options.len() => {
                let opt = &d.options[n as usize - 1];
                let always = is_allow_always_parts(&opt.option_id, &kind_word(opt.kind));
                let standing = always
                    || opt.option_id == "allow_session"
                    || kind_word(opt.kind) == "allow_session";
                if standing && !token_owner {
                    Err((403, "only an owner token may grant beyond this call".into()))
                } else if always && !own {
                    Err((
                        400,
                        "allow_always can only be answered from a TUI head".into(),
                    ))
                } else if always {
                    let rule = match pattern.as_deref() {
                        Some(p) if !p.is_empty() => Some(p.to_string()),
                        _ => default_rule(&opt.label),
                    };
                    let option_id = opt.option_id.clone();
                    live.client
                        .answer_with(req_id, &option_id, rule.as_deref(), None)
                        .map(|_| ())
                        .map_err(|e| (502, format!("could not answer the card: {e}")))
                } else if pattern.is_some() {
                    Err((400, "pattern_not_allowed".into()))
                } else {
                    let option_id = opt.option_id.clone();
                    live.client
                        .answer_with(req_id, &option_id, None, None)
                        .map(|_| ())
                        .map_err(|e| (502, format!("could not answer the card: {e}")))
                }
            }
            (Some(_), _) => Err((400, "choice out of range".into())),
            (None, Some(_)) => Err((400, "a permission card takes `choice`, not `text`".into())),
            (None, None) => Err((400, "`choice` is required".into())),
        }
    };
    live.detach();
    match answered {
        Ok(()) => reply::json(
            stream,
            200,
            None,
            &json!({ "answered": true, "follow": follow }),
        ),
        Err((403, why)) => not_owner_answer(stream, &why),
        Err((status, why)) => card_error(stream, status, &why),
    }
}

fn card_error(stream: &mut TcpStream, status: u16, why: &str) {
    reply::json(stream, status, None, &json!({ "error": why }));
}

/// A card answer only an owner token may give: `error` is the flat word card refusals carry.
fn not_owner_answer(stream: &mut TcpStream, why: &str) {
    reply::json(
        stream,
        403,
        None,
        &json!({ "error": "not_owner", "code": "not_owner", "message": why }),
    );
}

/// The `code` of a 409 on `POST /v1/cards/answer` for a card that is no longer open.
pub const CARD_EXPIRED: &str = "card_expired";

/// A card no longer open: settled, answered elsewhere, or its session gone. `error` keeps the
/// flat word older clients match; `code` tells a refusal that leaves the card standing apart.
fn card_expired(stream: &mut TcpStream) {
    reply::json(
        stream,
        409,
        None,
        &json!({ "error": "stale", "code": CARD_EXPIRED }),
    );
}

/// `POST /v1/cards/secret`: `{"model","req_id","value":"..."}` gives the value a program is
/// waiting for, `{"model","req_id","refuse":true}` refuses it, this command only. 200
/// `{"accepted":true}` when a helper was waiting on the card, `{"accepted":false}` when nothing
/// was; 404 `{"error":"stale"}` when the card is no longer open; 400 for a body that sends both,
/// neither, or a value over `SECRET_VALUE_MAX` bytes (`value_too_long`).
///
/// The value is read out of the body and written to exactly one frame. It is never in a log line,
/// never in an error sentence, never in the reply: every string this route answers with is a word
/// it already had.
fn cards_secret_route(
    stream: &mut TcpStream,
    server: &Server,
    label: &str,
    owner: bool,
    body: &[u8],
) {
    let v = match json_body(body) {
        Ok(v) => v,
        Err(why) => return card_error(stream, 400, &why),
    };
    let model = v
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let req_id = v
        .get("req_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if model.is_empty() || req_id.is_empty() {
        return card_error(stream, 400, "`model` and `req_id` are required");
    }
    let refuse = match v.get("refuse") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return card_error(stream, 400, "`refuse` must be true or false"),
    };
    let value = match v.get("value") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.len() > SECRET_VALUE_MAX {
                // Said without quoting what was sent: the body IS the value.
                return card_error(stream, 400, "value_too_long");
            }
            Some(s.clone())
        }
        Some(_) => return card_error(stream, 400, "`value` must be a string"),
    };
    let value = match (value, refuse) {
        (Some(_), Some(true)) => {
            return card_error(stream, 400, "send `value` or `refuse`, not both");
        }
        (Some(s), _) => Some(s),
        (None, Some(true)) => None,
        (None, Some(false)) => {
            return card_error(stream, 400, "send `value`, or `refuse: true`");
        }
        (None, None) => return card_error(stream, 400, "`value` or `refuse` is required"),
    };
    let row = match resolve_exposed(server, model) {
        Ok(Some(r)) if server.reaches_row(label, owner, &r) => r,
        Ok(_) => return card_error(stream, 404, &no_session_said(model)),
        Err(why) => return card_error(stream, 500, &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return card_error(stream, 502, &why),
    };
    if !live.secrets.iter().any(|s| s.req_id == req_id) {
        live.detach();
        return card_error(stream, 404, "stale");
    }
    let gave_value = value.is_some();
    let sent = live.client.secret(req_id, value);
    if let Err(e) = sent {
        live.detach();
        // `{e}` is the socket's own words about the write, and the frame is not in it.
        return card_error(stream, 502, &format!("could not answer the card: {e}"));
    }
    let accepted = secret_settled(&mut live, req_id, &identity, gave_value);
    live.detach();
    reply::json(stream, 200, None, &json!({ "accepted": accepted }));
}

/// Whether the session took what this head just sent. The daemon's `SecretSettled` for the ask is
/// the word on it: `given` says a value reached a helper, and a `by` that is not this identity
/// means another head answered first. A refusal this head sent is an answer the ask took, so it
/// is not read as a miss. Nothing matched here is the value, and nothing is kept.
fn secret_settled(live: &mut Live, req_id: &str, identity: &str, gave_value: bool) -> bool {
    let until = Instant::now() + SECRET_SETTLE_PATIENCE;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // The frame went and nothing came back inside the patience. The card was open when it
            // was checked, so the answer is that it landed; the daemon's own `secret_late` is the
            // word on anything that arrived after.
            return true;
        }
        match live.rx.recv_timeout(left) {
            Ok(Inbound::Frame(ServerFrame::Event(Envelope { event, .. }))) => match event {
                SessionEvent::SecretSettled {
                    req_id: settled,
                    given,
                    by,
                } if settled == req_id => {
                    return by == identity && (given || !gave_value);
                }
                SessionEvent::Warning { code, detail, .. }
                    if code == "secret_late"
                        && detail.contains(identity)
                        && detail.contains(req_id) =>
                {
                    return false;
                }
                _ => {}
            },
            // The connection ended on the daemon's side: the frame it took is what it took.
            Ok(Inbound::Frame(ServerFrame::Bye { .. })) => return true,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return true,
        }
    }
}

fn query_param(path_and_query: &str, name: &str) -> Option<String> {
    let query = path_and_query.split_once('?')?.1;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(k) == name {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    None => {
                        out.push(b[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A path segment as the client encoded it: `%XX` is decoded and `+` stays a plus - a path is
/// not a form.
fn decode_segment(s: &str) -> String {
    percent_decode(&s.replace('+', "%2B"))
}

/// The `{model}` of `/v1/sessions/{model}/interrupt`, decoded: what a chat addresses.
fn interrupt_target(path: &str) -> Option<String> {
    let model = path
        .strip_prefix(PATH_SESSIONS)?
        .strip_prefix('/')?
        .strip_suffix("/interrupt")?;
    (!model.is_empty()).then(|| decode_segment(model))
}

/// A chat message that is exactly `/stop`: the interrupt, said in the chat's own words.
fn stop_route(stream: &mut TcpStream, row: &Exposed, live: &mut Live, streaming: bool) {
    let said = match live.running.as_ref() {
        None => "nothing is running in this session, so there is nothing to stop".to_string(),
        Some(_) => match interrupt_turn(live, "librechat /stop") {
            Ok(Stopped::Ended) => "stopped".to_string(),
            Ok(Stopped::Pending) => {
                "the stop was sent; the turn has not reported its end yet".to_string()
            }
            Ok(Stopped::Refused(reason)) => format!("the stop was refused: {reason}"),
            Err(why) => return openai_error(stream, 502, &why),
        },
    };
    let body = {
        let mut e = Emitter::new(stream, streaming, &row.model_id);
        let _ = e.content(&said);
        e.conclude("stop")
    };
    if let Some(body) = body {
        reply::json(stream, 200, None, &body);
    }
}

/// `POST /v1/sessions/{model}/interrupt`: the Stop button. `model` is what a chat addresses, the
/// `<title>@<box>` id or the session id ([`resolve_exposed`]), and every token that may chat may
/// call it. The answer waits for the turn to report its end, as long as STOP_PATIENCE.
fn interrupt_route(stream: &mut TcpStream, server: &Server, label: &str, owner: bool, model: &str) {
    let row = match resolve_exposed(server, model) {
        Ok(Some(r)) if server.reaches_row(label, owner, &r) => r,
        Ok(_) => return openai_error(stream, 404, &no_session_said(model)),
        Err(why) => return openai_error(stream, 500, &why),
    };
    let identity = head_identity(label);
    let mut live = match attach_live(&row.socket, &row.session_id, &identity) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    let Some(turn_id) = live.running.clone() else {
        live.detach();
        return reply::json(stream, 200, None, &json!({ "interrupting": false }));
    };
    let stopped = interrupt_turn(&mut live, "librechat stop button");
    live.detach();
    match stopped {
        Ok(Stopped::Ended | Stopped::Pending) => reply::json(
            stream,
            202,
            None,
            &json!({ "interrupting": true, "turn_id": turn_id }),
        ),
        Ok(Stopped::Refused(reason)) => api_error(
            stream,
            409,
            "refused",
            &format!("the daemon refused the interrupt: {reason}"),
        ),
        Err(why) => openai_error(stream, 502, &why),
    }
}

/// What became of an `Interrupt` sent to the session's running turn.
enum Stopped {
    /// The turn reported its end: `TurnInterrupted`, `TurnEnded` or `TurnFailed`.
    Ended,
    /// STOP_PATIENCE passed with no end reported: the interrupt is still on its way.
    Pending,
    /// The daemon refused the frame.
    Refused(String),
}

/// The interrupt every stop goes through - a `/stop` chat message and the Stop button's
/// `POST /v1/sessions/{model}/interrupt` - then the wait, as long as STOP_PATIENCE, for the turn
/// to report its end. A client gone never reaches this: that is a detach, not an interrupt.
fn interrupt_turn(live: &mut Live, reason: &str) -> Result<Stopped, String> {
    live.client
        .interrupt(0, reason)
        .map_err(|e| format!("could not send the interrupt: {e}"))?;
    let deadline = Instant::now() + STOP_PATIENCE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Stopped::Pending);
        }
        match live.rx.recv_timeout(left.min(HEARTBEAT)) {
            Ok(Inbound::Frame(ServerFrame::Event(env))) => {
                let _ = live.client.ack(Ack {
                    seq: env.seq,
                    rendered: 1,
                    filtered: 0,
                });
                if matches!(
                    &env.event,
                    SessionEvent::TurnInterrupted { .. }
                        | SessionEvent::TurnEnded { .. }
                        | SessionEvent::TurnFailed { .. }
                ) {
                    return Ok(Stopped::Ended);
                }
            }
            Ok(Inbound::Frame(ServerFrame::Rejected { reason, .. })) => {
                return Ok(Stopped::Refused(reason));
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(Stopped::Pending),
        }
    }
}

enum FollowEnd {
    Ended,
    /// The turn was interrupted while this stream followed it: the stream ends on `_Stopped._`.
    Interrupted,
    Card,
    Failed(String),
    Timeout,
    /// No reply before the first-token deadline. `taken` is false when the prompt's own
    /// row was never seen - the turn it asked for did not start; `activity` is what the session
    /// last said it waits on.
    NoReply {
        patience: Duration,
        taken: bool,
        activity: Activity,
    },
    ClientGone,
}

/// The words a `User` row carries: its text parts joined, which is what the daemon stored.
fn row_said(item: &TranscriptItem) -> Option<String> {
    let TranscriptItem::User { parts, .. } = item else {
        return None;
    };
    Some(
        parts
            .iter()
            .filter_map(|p| match p {
                UserPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Whether this row is the prompt this stream sent. The daemon records a person's words as
/// typed and a peer's under the sender's handle ([`Speaker::signed`]), so the binding cannot ask
/// for the operator's signature: a chat head an older daemon classifies as a peer records the
/// operator's prompt as `Peer`, and its row carries the handle in front. A steer that coalesced
/// with the operator's prompt before it is one row with both lines.
fn prompt_row_matches(item: &TranscriptItem, want: &str) -> bool {
    let Some(said) = row_said(item) else {
        return false;
    };
    if said.trim() == want.trim() {
        return true;
    }
    let TranscriptItem::User { speaker, .. } = item else {
        return false;
    };
    match speaker {
        Speaker::Peer { from } => Speaker::signed(from, want).trim() == said.trim(),
        Speaker::Operator => said.lines().any(|line| line.trim() == want.trim()),
        Speaker::Agent => false,
    }
}

fn outcome_word(o: &ToolOutcome) -> &'static str {
    match o {
        ToolOutcome::Ok => "ok",
        ToolOutcome::Abstained { .. } => "abstained",
        ToolOutcome::Failed { .. } => "failed",
        ToolOutcome::Denied { .. } => "denied",
        ToolOutcome::Timeout => "timeout",
        ToolOutcome::NotRun { .. } => "not run",
        ToolOutcome::Backgrounded { .. } => "backgrounded",
    }
}

/// The one line a tool call becomes in the assistant's content: `> bash: cargo test -p x - ok, 412
/// passed`.
fn tool_line(name: &str, target: &str, outcome: &ToolOutcome, payload: &str) -> String {
    let short = tool_summary(payload);
    let head = if target.trim().is_empty() {
        format!("> {name}")
    } else {
        format!("> {name}: {}", target.trim())
    };
    if short.is_empty() {
        format!("{head} - {}", outcome_word(outcome))
    } else {
        format!("{head} - {}, {short}", outcome_word(outcome))
    }
}

fn tool_summary(payload: &str) -> String {
    payload
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect()
}

/// How much of a tool's output travels in the chat: enough to read, never the whole file.
pub const TOOL_OUTPUT_LIMIT: usize = 4000;

/// How much of a tool's arguments travel in the chat: a whole command line, not a 50 KB patch.
/// The whole of them is one route away, at `/v1/sessions/{model}/tool/{id}`.
pub const TOOL_ARGS_LIMIT: usize = 2000;

/// What the stream holds about one tool call besides the row's payload: the arguments as the model
/// sent them, and what the whole output weighed when the row carries a seam instead of it. The
/// whole text is deliberately not here - the chat asks the tool route for that by `id`.
#[derive(Debug, Clone, Default)]
pub struct ToolFacts {
    /// The arguments exactly as the model sent them: raw JSON text, empty for a call with none.
    pub args: String,
    /// What the whole output weighed, from the daemon's finish event.
    pub full_bytes: Option<u64>,
    /// The 16-hex name of the spill file, when the output spilled and the row is a seam of it.
    pub spill: Option<String>,
    /// When the call started running, epoch ms.
    pub started_ms: Option<u64>,
    /// How long it ran, in ms: the result row's `ran_ms`, else the events' clocks.
    pub duration_ms: Option<u64>,
}

impl ToolFacts {
    /// Take the clock off a stored result row: the daemon's `ran_ms`, and the row's own time, which
    /// is the call's end. The row wins over the events, so the stream and the history replay of one
    /// row draw the same fence. A zero is no clock, never 1970.
    fn timed(mut self, ran_ms: Option<u64>, row_ts: u64) -> Self {
        let Some(ms) = ran_ms else {
            return self;
        };
        self.duration_ms = Some(ms);
        self.started_ms = (row_ts > ms).then(|| row_ts - ms);
        self
    }
}

/// Take the first `limit` characters of `text`, saying so in the text when it was cut.
fn bound_chars(text: &str, limit: usize) -> (String, bool) {
    let taken: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        (format!("{taken}\n… truncated"), true)
    } else {
        (taken, false)
    }
}

/// The arguments as the chat reads them: the object they are when the whole text fits the bound,
/// otherwise the bounded text. A cut call is never shown as an object, so a client that renders
/// `args` cannot be handed half a command and asked to believe it is one.
fn args_value(raw: &str) -> (Value, bool) {
    if raw.trim().is_empty() {
        return (json!({}), false);
    }
    let (text, cut) = bound_chars(raw, TOOL_ARGS_LIMIT);
    if cut {
        return (Value::String(text), true);
    }
    (
        serde_json::from_str(raw).unwrap_or(Value::String(raw.to_owned())),
        false,
    )
}

/// The tool fence's `version`, kept at 1 so deployed clients keep parsing it.
pub use letibot_wire::fence::TOOL_VERSION as TOOL_FENCE_VERSION;

/// The JSON contract of one tool call, followed by the blockquote fallback in comment markers.
///
/// The fence is a bounded preview; `GET /v1/sessions/{model}/tool/{id}` answers the whole. `edits`
/// (from `diffs::file_diffs`) lets a chat card draw the diff from the fence alone, and is left out
/// for a call that changed no file.
pub fn tool_block(
    call_id: &str,
    name: &str,
    target: &str,
    outcome: &ToolOutcome,
    payload: &str,
    edits: &[Value],
    facts: &ToolFacts,
) -> String {
    let (output, preview_cut) = bound_chars(payload, TOOL_OUTPUT_LIMIT);
    let (args, args_cut) = args_value(&facts.args);
    // `full_bytes` is what the daemon measured. Without its finish event this head has only the
    // row, and the row is all there is.
    let output_bytes = facts.full_bytes.unwrap_or(payload.len() as u64);
    // The words a person reads, beside the id they stand for. `name` stays raw and first: the fork's
    // parser reads it as the tool's identity and matches the fallback blockquote on it, so a label
    // put there would break both. `server` is its own field because the label names the tool, not
    // where it was mounted from - the chat's "in {{server}}" subtitle is the same fact.
    use letibot_transcript::tool_labels::{mcp_parts, tool_label};
    let json = letibot_wire::contract::Tool {
        // Still version 1 on the wire: a deployed chat drops a fence whose version it does not
        // know, and every key added since is one an older parser ignores.
        version: TOOL_FENCE_VERSION,
        id: call_id.to_string(),
        name: name.to_string(),
        target: target.trim().to_string(),
        outcome: outcome_word(outcome),
        summary: tool_summary(payload),
        output,
        output_bytes,
        // The chat is not seeing the whole output: either the bound cut it here, or the row itself
        // is the seam of a result that went to the spill store.
        output_truncated: preview_cut || output_bytes > payload.len() as u64,
        args,
        args_bytes: facts.args.len() as u64,
        args_truncated: args_cut,
        edits: edits.to_vec(),
        spill: facts.spill.clone().filter(|h| !h.is_empty()),
        label: tool_label(name),
        server: mcp_parts(name).map(|(server, _)| server.to_string()),
        started_ms: facts.started_ms,
        duration_ms: facts.duration_ms,
    }
    .to_value();
    let fallback = tool_line(name, target, outcome, payload);
    letibot_wire::fence::block(TOOL_FENCE, &json.to_string(), &fallback)
}

/// The fence for one tool result and the file contracts it drew, from the row's own excerpts.
/// Every reader of a tool row comes through here - the live stream at `follow_turn`, and the
/// history replay of the same row - so which of them read a call cannot change what its card
/// draws. The contracts come back as well, because the stream adds them up into the turn's file
/// summary.
fn tool_fence(
    call_id: &str,
    name: &str,
    target: &str,
    outcome: &ToolOutcome,
    payload: &str,
    edits: &[ToolEditExcerpt],
    facts: &ToolFacts,
) -> (String, Vec<Value>) {
    let contracts = diffs::file_diffs(edits, &mut diffs::Budget::default());
    (
        tool_block(call_id, name, target, outcome, payload, &contracts, facts),
        contracts,
    )
}

/// Append a fenced block to the content, keeping it on its own markdown line.
fn emit_fenced_block(emitter: &mut Emitter<'_>, block: &str) -> bool {
    let prefix = if emitter.content.is_empty() || emitter.content.ends_with('\n') {
        String::new()
    } else {
        "\n".to_string()
    };
    emitter.content(&format!("{prefix}{block}\n"))
}

/// Say the stream's opening paragraphs, in order, each in a paragraph of its own: that the session
/// had to be woken, that the prompt joined a running turn. False once the client is gone.
fn emit_opening(emitter: &mut Emitter<'_>, opening: &[String]) -> bool {
    opening.iter().all(|block| emit_notice(emitter, block))
}

/// Append a provider notice to the content in its own paragraph: a fence is only a markdown block
/// when it opens a line of its own, and the text the turn says after it must not be glued to its
/// close.
fn emit_notice(emitter: &mut Emitter<'_>, block: &str) -> bool {
    let prefix = paragraph_break(emitter);
    emitter.content(&format!("{prefix}{block}\n"))
}

/// What puts the next block at the start of its own paragraph: a fence glued to the text before
/// it is not a fence to the client's parser.
fn paragraph_break(emitter: &Emitter<'_>) -> &'static str {
    match emitter.content.as_str() {
        s if s.is_empty() || s.ends_with("\n\n") => "",
        s if s.ends_with('\n') => "\n",
        _ => "\n\n",
    }
}

/// An own card, in its own paragraph after whatever the stream said before it.
fn emit_card(emitter: &mut Emitter<'_>, card: &PendingCard) -> bool {
    let prefix = paragraph_break(emitter);
    emitter.content(&format!("{prefix}{}", card_block(card)))
}

/// Follow the session's events until the turn ends or raises a card. `wait` says whether the
/// user's own row must be seen first (a prompt that may be waiting behind a running turn).
/// `workspace` is the session's own tree, which is what a media item that names a file is
/// measured against.
fn follow_turn(
    emitter: &mut Emitter<'_>,
    live: &mut Live,
    server: &Server,
    session_id: &str,
    workspace: &Path,
    wait: Option<(String, String)>,
) -> FollowEnd {
    let deadline = Instant::now() + server.turn_patience;
    // The first-token deadline. A model endpoint that is down or stuck, or a prompt
    // still queued behind a card, may not hold this stream open for the whole half hour: before
    // the first token (or the prompt's own row) the stream ends with a notice saying what held it.
    let first_token_at = Instant::now() + server.first_token;
    let mut spoke = false;
    let mut taken = wait.is_none();
    let wait_text = wait.as_ref().map(|(text, _)| text.clone());
    let wait_id = wait.as_ref().map(|(_, id)| id.clone());
    // The attach's reading of the turn, for the status row a chat polls while this stream is
    // quiet; the events below fold into it from here. This request is already counted among the
    // completions on the session and has folded nothing yet, so it is spared.
    server.seed_progress(session_id, &live.progress, 1);
    // This prompt's claim on that row while it waits in the queue, taken off on every exit, and
    // whether a prompt ahead of it was taken since: a turn is then opening for that prompt, and
    // counts as the one ahead until its own round says so.
    let mut claim: Option<QueuedClaim<'_>> = None;
    let mut opening = false;
    let mut calls: HashMap<String, (String, String)> = HashMap::new();
    let mut finished: HashMap<String, ToolOutcome> = HashMap::new();
    // What each call's fence needs beyond the row: arguments from the assistant's row, the whole
    // output's size and spill locator from the finish event.
    let mut tool_facts: HashMap<String, ToolFacts> = HashMap::new();
    let mut emitted: HashSet<String> = HashSet::new();
    // Row ids already sent on the stream: a large row is announced empty and then bodied, so the
    // pair must not draw twice.
    let mut rows: HashSet<String> = HashSet::new();
    // The history-style turn id each row carries, and where the row before it left the boundary:
    // seeded from the attach snapshot by the replay's own reading, so the prompt this completion
    // sent opens the turn and a wake after it opens another (`Turns`).
    let mut turns = Turns {
        turn: live.turn.clone(),
        boundary: live.boundary,
        ..Turns::default()
    };
    // Every file this turn changed, so the stream can close with the summary the card draws.
    let mut files = diffs::TurnFiles::default();
    let mut round_text = 0usize;
    let mut round_reasoning = 0usize;
    // A follow attaches at the tip: an own card raised between the answer and this attach is in
    // the snapshot only, and the turn waits on it. The stream ends at it as at a live one.
    if wait.is_none()
        && let Some(card) = live
            .open
            .iter()
            .filter_map(|d| card_from_open(d, session_id, &server.seat_names))
            .find(|c| c.owner.streams_into_chat() && server.card_owed(session_id, &c.req_id))
    {
        if !emit_card(emitter, &card) {
            return FollowEnd::ClientGone;
        }
        server.mark_delivered(session_id, &card.req_id);
        return FollowEnd::Card;
    }
    loop {
        let until = if spoke {
            deadline
        } else {
            deadline.min(first_token_at)
        };
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return if emitter.gone {
                FollowEnd::ClientGone
            } else if spoke || Instant::now() < first_token_at {
                // The turn's own deadline passed (or the turn had already spoken): the turn is
                // still running, so the stream says it continues rather than blaming no reply.
                FollowEnd::Timeout
            } else {
                FollowEnd::NoReply {
                    patience: server.first_token,
                    taken,
                    activity: live.activity.clone(),
                }
            };
        }
        let inbound = match live.rx.recv_timeout(left.min(HEARTBEAT)) {
            Ok(i) => i,
            Err(RecvTimeoutError::Timeout) => {
                if emitter.gone || !emitter.heartbeat() {
                    return FollowEnd::ClientGone;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                return FollowEnd::Failed("the head's event feed stopped".into());
            }
        };
        let frame = match inbound {
            Inbound::Frame(f) => f,
            Inbound::Unreadable(_) => continue,
        };
        match frame {
            ServerFrame::Event(Envelope { seq, event, ts, .. }) => {
                let _ = live.client.ack(Ack {
                    seq,
                    rendered: 1,
                    filtered: 0,
                });
                if let SessionEvent::ActivityChanged { activity } = &event {
                    live.activity = activity.clone();
                }
                // The turn's phase for the status row, from the same events the stream draws from.
                server.fold_progress(session_id, seq, ts, &event);
                // A provider trouble rides the stream as one `letibot-notice` line and never ends
                // it: a chat has no status line, and the notice is said to the person reading the
                // message, never into the model's context. The turn goes on underneath it.
                if let Some(notice) = notice_of(&event, ts) {
                    server.remember_notice(session_id, &event, ts);
                    let since = notices::age_ms(ts, letibot_sessionlog::registry::now_ms());
                    let id = notice_id(&notice.code, ts);
                    if !emit_notice(emitter, &notice_block(&notice, since, &id, session_id)) {
                        return FollowEnd::ClientGone;
                    }
                }
                // Only this session's OWN card streams: a board question relayed here is the
                // dock's - listed, answered, pushed - never the text's. An own card is owed even
                // before this prompt's row.
                if let Some(card) = card_from_event(&event, session_id, &server.seat_names)
                    && card.owner.streams_into_chat()
                {
                    if !emit_card(emitter, &card) {
                        return FollowEnd::ClientGone;
                    }
                    // The card is in the chat's message now: the watch must not announce it again.
                    server.mark_delivered(session_id, &card.req_id);
                    return FollowEnd::Card;
                }
                let (row_id, row): (Option<&str>, Option<&TranscriptItem>) = match &event {
                    SessionEvent::TranscriptAppended {
                        item_id,
                        item: Some(item),
                        ..
                    } => (Some(item_id.as_str()), Some(item.as_ref())),
                    SessionEvent::TranscriptContent { item_id, item } => {
                        (Some(item_id.as_str()), Some(item.as_ref()))
                    }
                    _ => (None, None),
                };
                if !taken {
                    // The row is matched by the words this stream sent, whatever speaker the
                    // daemon recorded - a chat head an older daemon classifies as a peer signs it.
                    // A failed turn before our row is the turn we are queued behind, not ours.
                    if let (Some(want), Some(row)) = (&wait_text, row)
                        && prompt_row_matches(row, want)
                    {
                        taken = true;
                        // Its turn is opening: the claim on the status row is over.
                        claim = None;
                        // The prompt this completion sent is the chat's own message: it opens the
                        // turn, and is not sent back as a row - whatever speaker the daemon gave it.
                        if let Some(id) = row_id {
                            turns.open(id, false, "");
                        }
                    } else if claim.is_some()
                        && row.is_some_and(|r| matches!(r, TranscriptItem::User { .. }))
                    {
                        // A prompt ahead of ours was taken, a steer landed: our place moved, and
                        // the taken one's turn is opening.
                        opening = true;
                        let _ = live.client.list_queued_prompts();
                    }
                    continue;
                }
                match &event {
                    SessionEvent::Delta { target, text, .. } => {
                        spoke = true;
                        use letibot_sessionlog::event::DeltaTarget;
                        match target {
                            DeltaTarget::Text => {
                                round_text += text.len();
                                if !emitter.content(text) {
                                    return FollowEnd::ClientGone;
                                }
                            }
                            DeltaTarget::Reasoning => {
                                round_reasoning += text.len();
                                if !emitter.reasoning(text) {
                                    return FollowEnd::ClientGone;
                                }
                            }
                            DeltaTarget::ToolCall => {}
                        }
                    }
                    SessionEvent::ToolCallProposed {
                        call_id,
                        name,
                        target,
                        ..
                    } => {
                        calls.insert(call_id.clone(), (name.clone(), target.clone()));
                    }
                    // The call's clock from the events, for a call whose result row never came.
                    SessionEvent::ToolStarted { call_id, .. } if ts > 0 => {
                        tool_facts.entry(call_id.clone()).or_default().started_ms = Some(ts);
                    }
                    SessionEvent::ToolFinished {
                        call_id,
                        outcome,
                        full_bytes,
                        spill,
                        ..
                    } => {
                        finished.insert(call_id.clone(), outcome.clone());
                        let facts = tool_facts.entry(call_id.clone()).or_default();
                        facts.full_bytes = Some(*full_bytes);
                        facts.spill = spill.clone();
                        if let Some(from) = facts.started_ms
                            && ts >= from
                        {
                            facts.duration_ms = Some(ts - from);
                        }
                    }
                    SessionEvent::TranscriptAppended { .. }
                    | SessionEvent::TranscriptContent { .. } => {
                        if let Some(row) = row {
                            match row {
                                TranscriptItem::Assistant { text, .. }
                                    if round_text == 0 && !text.trim().is_empty() =>
                                {
                                    spoke = true;
                                    round_text = text.len();
                                    if !emitter.content(text) {
                                        return FollowEnd::ClientGone;
                                    }
                                }
                                TranscriptItem::Reasoning { text, .. }
                                    if round_reasoning == 0 && !text.is_empty() =>
                                {
                                    spoke = true;
                                    round_reasoning = text.len();
                                    if !emitter.reasoning(text) {
                                        return FollowEnd::ClientGone;
                                    }
                                }
                                TranscriptItem::ToolResult {
                                    call_id,
                                    name,
                                    outcome,
                                    payload,
                                    edits,
                                    media,
                                    blobs,
                                    ran_ms,
                                    ..
                                } if emitted.insert(call_id.clone()) => {
                                    let target = calls
                                        .get(call_id)
                                        .map(|c| c.1.as_str())
                                        .unwrap_or_default();
                                    // The diff is built once: the card draws these contracts and
                                    // the turn's summary adds up the same numbers, so the two
                                    // cannot disagree about one change.
                                    let facts = tool_facts
                                        .get(call_id)
                                        .cloned()
                                        .unwrap_or_default()
                                        .timed(*ran_ms, ts);
                                    let (block, contracts) = tool_fence(
                                        call_id, name, target, outcome, payload, edits, &facts,
                                    );
                                    files.add(&contracts);
                                    if !emit_fenced_block(emitter, &block) {
                                        return FollowEnd::ClientGone;
                                    }
                                    // What the call made that is not text is a fence of its own,
                                    // right after the one that names the call: a card is drawn from
                                    // the pair, and the bytes stay one GET away.
                                    if matches!(outcome, ToolOutcome::Ok) {
                                        let made = media::items_with(
                                            session_id,
                                            call_id,
                                            &facts.args,
                                            workspace,
                                            media.as_ref(),
                                            blobs,
                                        );
                                        let block = if emitter.reads_media {
                                            media::block(call_id, &made)
                                        } else {
                                            media::plain(&made)
                                        };
                                        if !made.is_empty() && !emit_fenced_block(emitter, &block) {
                                            return FollowEnd::ClientGone;
                                        }
                                    }
                                }
                                // The arguments live here and nowhere else on the wire: the row of
                                // the call itself carries only a digest of them.
                                TranscriptItem::Assistant { tool_calls, .. } => {
                                    for call in tool_calls {
                                        tool_facts.entry(call.id.clone()).or_default().args =
                                            call.arguments.clone();
                                    }
                                }
                                _ => {}
                            }
                        }
                        // The record's other rows ride the stream as their own event: a notice the
                        // turn was handed (a room message, a monitor note) or a prompt another head
                        // sent. Every row moves the turn as history reads it: an operator's prompt
                        // opens one, and so does a wake after a finished answer.
                        if let (Some(id), Some(row)) = (row_id, row)
                            && rows.insert(id.to_string())
                        {
                            let json = serde_json::to_value(row).ok();
                            turns.step(
                                id,
                                letibot_tokencore::store::item_kind(row),
                                Some(row),
                                json.as_ref(),
                            );
                            let woke = turns.woke;
                            if let Some(entry) = live_row(id, row, ts, turns.turn.as_deref(), woke)
                                && !emitter.row(&entry)
                            {
                                return FollowEnd::ClientGone;
                            }
                        }
                    }
                    SessionEvent::TurnFinished { ends_turn, .. } => {
                        if *ends_turn {
                            flush_tool_lines(emitter, &calls, &finished, &tool_facts, &mut emitted);
                            if !emit_files_block(emitter, &files) {
                                return FollowEnd::ClientGone;
                            }

                            return FollowEnd::Ended;
                        }
                        round_text = 0;
                        round_reasoning = 0;
                    }
                    SessionEvent::TurnEnded { .. } => {
                        flush_tool_lines(emitter, &calls, &finished, &tool_facts, &mut emitted);
                        if !emit_files_block(emitter, &files) {
                            return FollowEnd::ClientGone;
                        }
                        return FollowEnd::Ended;
                    }
                    SessionEvent::TurnInterrupted { .. } => {
                        flush_tool_lines(emitter, &calls, &finished, &tool_facts, &mut emitted);
                        // An interrupted turn changed what it changed: the summary says which files
                        // and how far, which is exactly what a stopped turn's reader wants.
                        if !emit_files_block(emitter, &files) {
                            return FollowEnd::ClientGone;
                        }
                        return FollowEnd::Interrupted;
                    }
                    SessionEvent::TurnFailed { error, .. } => {
                        return FollowEnd::Failed(error.clone());
                    }
                    _ => {}
                }
            }
            ServerFrame::Accepted {
                client_request_id, ..
            } => {
                // The daemon took our prompt. Until its row opens the turn the status row says it
                // is queued, so ask the queue where it stands; the answer is the next arm.
                if !taken && wait_id.as_deref() == Some(client_request_id.as_str()) {
                    let _ = live.client.list_queued_prompts();
                }
            }
            ServerFrame::QueuedPrompts { queued, .. } => {
                // Our row's place: the prompts ahead of it, and the running turn counted when one
                // is in flight or opening. A row the daemon no longer holds is one it is starting,
                // and one with nothing ahead of it on an idle session is the same: no wait to
                // speak of.
                if let Some(mine) = wait_id.as_deref().filter(|_| !taken)
                    && let Some((rows, at)) = queued
                        .iter()
                        .enumerate()
                        .find_map(|(i, q)| (q.id == mine).then_some((i as u64, q.enqueued_ms)))
                {
                    let ahead = rows + u64::from(opening || server.a_turn_is_in_flight(session_id));
                    if ahead == 0 {
                        claim = None;
                    } else {
                        server.hold_queued(
                            session_id,
                            progress::Queued {
                                id: mine.to_string(),
                                since_ms: at,
                                ahead,
                            },
                        );
                        claim.get_or_insert_with(|| QueuedClaim {
                            server,
                            session: session_id,
                            id: mine.to_string(),
                        });
                    }
                }
            }
            ServerFrame::Rejected {
                client_request_id,
                reason,
                ..
            } => {
                if let Some((_, mine)) = &wait
                    && mine == &client_request_id
                {
                    return FollowEnd::Failed(format!("the daemon refused the prompt: {reason}"));
                }
                if wait_text.is_none() {
                    return FollowEnd::Failed(format!("the daemon refused the answer: {reason}"));
                }
            }
            ServerFrame::Bye { reason } => {
                return FollowEnd::Failed(format!("the daemon went away: {reason}"));
            }
            _ => {}
        }
    }
}

/// Emit the lines of calls that finished without a tool result row this head could see. No media
/// fence with them: a call with no row carries no media, and the media route answers an id out of
/// those same rows, so a fence here would name one nothing can answer for.
fn flush_tool_lines(
    emitter: &mut Emitter<'_>,
    calls: &HashMap<String, (String, String)>,
    finished: &HashMap<String, ToolOutcome>,
    facts: &HashMap<String, ToolFacts>,
    emitted: &mut HashSet<String>,
) {
    for (call_id, outcome) in finished {
        if emitted.insert(call_id.clone()) {
            let (name, target) = calls
                .get(call_id)
                .cloned()
                .unwrap_or_else(|| (String::new(), String::new()));
            if name.is_empty() {
                continue;
            }
            let empty = ToolFacts::default();
            let block = tool_block(
                call_id,
                &name,
                &target,
                outcome,
                "",
                &[],
                facts.get(call_id).unwrap_or(&empty),
            );
            let _ = emit_fenced_block(emitter, &block);
        }
    }
}

/// The turn's changed files as one fence, written where the turn ends. A turn that changed nothing
/// writes nothing: an empty card is not a fact.
fn emit_files_block(emitter: &mut Emitter<'_>, files: &diffs::TurnFiles) -> bool {
    match files.contract() {
        Some(v) => emit_fenced_block(emitter, &diffs::files_block(&v)),
        None => true,
    }
}

/// Run the mode and return the exit code. The address is bound exactly as given, and the token
/// file's mode is checked before the listener opens.
pub fn run(options: Options) -> i32 {
    let Some(addr) = options.listen else {
        eprintln!("letibot-mcp head-api: --listen ADDR:PORT is required; this server is HTTP only");
        return 2;
    };
    let path = options.token_file.unwrap_or_default();
    // An empty file is a server with no tokens yet: `/login chat <code>` is how the first arrives.
    let tokens = match crate::web::token_file_text(&path)
        .and_then(|text| parse_tokens(&path, &text, true))
    {
        Ok(t) => t,
        Err(why) => {
            eprintln!("letibot-mcp head-api: {why}");
            return 2;
        }
    };
    let notify = match (&options.notify_url, &options.notify_token_file) {
        (Some(url), Some(token_path)) => {
            let token = match read_notify_token(token_path) {
                Ok(t) => t,
                Err(why) => {
                    eprintln!("letibot-mcp head-api: {why}");
                    return 2;
                }
            };
            match Notifier::new(url, &token) {
                Ok(n) => Some(n),
                Err(why) => {
                    eprintln!("letibot-mcp head-api: --notify-url: {why}");
                    return 2;
                }
            }
        }
        _ => None,
    };
    let store = match crate::daemon::default_store() {
        Ok(s) => s,
        Err(why) => {
            eprintln!("letibot-mcp head-api: {why}");
            return 2;
        }
    };
    let rundir = crate::daemon::rundir();
    let host = letibot_room::id::seat_host(&crate::channel::data_dir());
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("letibot-mcp head-api: cannot bind {addr}: {e}");
            return 1;
        }
    };
    let bound = listener.local_addr().unwrap_or(addr);
    let state_path = match options
        .state_file
        .clone()
        .or_else(letibot_paths::head_api_state)
    {
        Some(p) => p,
        None => {
            eprintln!(
                "letibot-mcp head-api: no place for head-api.json: set --state-file PATH or \
                 XDG_DATA_HOME, so a local `/login chat` can find this server"
            );
            return 2;
        }
    };
    let operator_secret = random_hex(24);
    if let Err(why) = write_state_file(&state_path, &bound.to_string(), &path, &operator_secret) {
        eprintln!("letibot-mcp head-api: {why}");
        return 2;
    }
    let notifying = notify
        .as_ref()
        .map(|n| {
            format!(
                "notify {} (secret from {})",
                n.url,
                options
                    .notify_token_file
                    .as_deref()
                    .unwrap_or(Path::new(""))
                    .display()
            )
        })
        .unwrap_or_else(|| "notifications off".to_string());
    eprintln!(
        "letibot-mcp head-api: serving OpenAI-compatible /v1 on http://{bound}; {} token(s) from {}; \
         store {}; box {host}; protocol {HEAD_API_PROTOCOL} (oldest client {HEAD_API_OLDEST_CLIENT}); \
         pairing on (state {}); {notifying}; terminal {}",
        tokens.len(),
        path.display(),
        store.display(),
        state_path.display(),
        if options.term {
            "on (owner tokens)"
        } else {
            "off"
        }
    );
    let hub = match hub::default_file() {
        Some(p) => match hub::load(&p, &std::env::var("HOME").unwrap_or_default()) {
            Ok(h) => h,
            Err(why) => {
                eprintln!("letibot-mcp head-api: {why}");
                return 2;
            }
        },
        None => None,
    };
    if let Some(h) = &hub {
        eprintln!(
            "letibot-mcp head-api: hub over box(es) {}",
            h.names().join(", ")
        );
    }
    let base = Server::new(tokens, store, rundir, host)
        .with_hub(hub)
        .with_marks_file(state_path.with_file_name("head-api-read-marks.json"))
        .with_names_file(state_path.with_file_name("head-api-names.json"))
        .with_projects_file(projects::default_registry())
        .with_token_file(&path)
        .with_operator_secret(&operator_secret)
        .with_seat_roster(Arc::new(RoomRoster::new()));
    let base = match options.first_token {
        Some(p) => base.with_first_token(p),
        None => base,
    }
    .with_term(options.term);
    let server = match notify {
        Some(n) => base.with_notify(n),
        None => base,
    };
    serve(listener, Arc::new(server));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A round that ended on tool calls left its turn in flight, and the fence and the stop name it.
    #[test]
    fn the_running_turn_is_named_while_its_tools_run() {
        let hub = letibot_sessionlog::hub::Hub::new("s-1");
        let ended = |ends_turn| SessionEvent::TurnFinished {
            turn_id: "t1".into(),
            finish_reason: letibot_sessionlog::event::FinishReason::Eos,
            usage: Default::default(),
            timings: Default::default(),
            ends_turn,
            prefix_check: None,
            dialect_template_sha: String::new(),
        };
        hub.publish(SessionEvent::TurnStarted {
            turn_id: "t1".into(),
            model: String::new(),
            ledger_head: String::new(),
            began_ms: None,
        });
        assert_eq!(running_turn(&hub.snapshot()).as_deref(), Some("t1"));
        hub.publish(ended(false));
        assert_eq!(running_turn(&hub.snapshot()).as_deref(), Some("t1"));
        hub.publish(ended(true));
        assert_eq!(running_turn(&hub.snapshot()), None);
    }

    fn setting(key: &str, value: &str, choices: &[&str]) -> SettingRow {
        SettingRow {
            key: key.into(),
            value: value.into(),
            source: String::new(),
            editable: String::new(),
            choices: choices.iter().map(|c| c.to_string()).collect(),
            tools: Vec::new(),
        }
    }

    /// The picker's groups come from the daemon's rows: keyless fleet blocks and `hosting = "self"`
    /// doors are self-hosted whether or not they resolve a key, a cloud door with a key is cloud, a
    /// down door is listed and marked, and a door with no key is left out. Pinned as a golden.
    #[test]
    fn self_hosted_doors_group_as_self_and_a_down_one_is_marked() {
        let rows = vec![
            setting(
                MODEL_KEY,
                "mia/ds-v4.1",
                &[
                    "local",
                    "live.qwe",
                    "glm/glm-5.4",
                    "deepseek41/ds-flash",
                    "mia/ds-v4.1",
                    "kimi/k3",
                ],
            ),
            setting(
                MODEL_FACTS_KEY,
                "",
                &[
                    "this box",
                    "at http://10.0.0.3:8081",
                    "1M window · $1 in / $2 out per M",
                    "524k window · unpriced · providers.toml",
                    "500k window · unpriced · providers.toml",
                    "256k window",
                ],
            ),
            setting(MODEL_KEYS_KEY, "glm,deepseek41,mia", &[]),
            setting(MODEL_KEYLESS_KEY, "local,live.qwe", &[]),
            setting(MODEL_SELF_KEY, "deepseek41,mia", &[]),
            setting(MODEL_DOWN_KEY, "deepseek41", &[]),
        ];
        let got = models_json(&rows).unwrap();
        let want: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/head_api/models-hosting.json"
        ))
        .unwrap();
        assert_eq!(got, want, "{}", serde_json::to_string_pretty(&got).unwrap());
    }

    /// A Claude Code row keeps its label and says its engine; a door's row gains no key it did not
    /// have, so a client that predates the rows reads the list as it always did.
    #[test]
    fn claude_code_rows_carry_their_label_and_engine() {
        let rows = vec![
            setting(
                MODEL_KEY,
                "claude/opus5.5",
                &["local", "glm/glm-5.4", "claude", "claude/opus5.5"],
            ),
            setting(MODEL_KEYS_KEY, "glm", &[]),
            setting(MODEL_KEYLESS_KEY, "local,claude", &[]),
            setting(
                MODEL_LABELS_KEY,
                "",
                &["", "", "Claude Code", "Claude Code · opus5.5"],
            ),
        ];
        let got = models_json(&rows).unwrap();
        let rows = got["models"].as_array().unwrap();
        let by_id = |id: &str| {
            rows.iter()
                .find(|r| r["id"] == id)
                .unwrap_or_else(|| panic!("{}", got))
        };
        assert_eq!(by_id("glm/glm-5.4")["label"], "glm/glm-5.4");
        assert!(by_id("glm/glm-5.4").get("engine").is_none(), "{}", got);
        assert_eq!(by_id("claude")["label"], "Claude Code");
        assert_eq!(by_id("claude")["engine"], "claude-code");
        assert_eq!(by_id("claude")["hosting"], "self");
        let opus = by_id("claude/opus5.5");
        assert_eq!(opus["label"], "Claude Code · opus5.5");
        assert_eq!(opus["engine"], "claude-code");
        assert_eq!(opus["current"], true);

        // And the box listing's rows: additive, labelled, with no session to speak to.
        let entries = letibot_harnessd::claude_engine::entries();
        assert!(
            entries.is_empty() || entries.len() == 6,
            "{:?}",
            entries.len()
        );
        let rows = claude_rows(entries.as_slice());
        for (row, e) in rows.iter().zip(&entries) {
            assert_eq!(row["id"], e.name);
            assert_eq!(row["label"], e.label);
            assert_eq!(row["engine"], "claude-code");
            assert_eq!(row["object"], "model");
            assert!(row.get("session_id").is_none(), "{row}");
        }
    }

    /// One word meant two things - a seat's program and a person's browser tab - and the queue has
    /// to treat them oppositely, so the chat front has a kind of its own.
    #[test]
    fn the_chat_front_attaches_as_its_own_head_and_not_as_a_seats() {
        assert_eq!(HEAD_KIND, letibot_sessionlog::peer::CHAT_HEAD_KIND);
        assert_ne!(
            HEAD_KIND,
            crate::daemon::HEAD_KIND,
            "a package's head and a person's chat window cannot share one word"
        );
        assert_eq!(
            letibot_sessionlog::peer::Role::of(HEAD_KIND),
            letibot_sessionlog::peer::Role::Operator,
            "a chat's prompt is the operator's own words and their cards are theirs to answer"
        );
        assert!(
            !letibot_sessionlog::stop::a_persons_head(HEAD_KIND),
            "and it is still nobody's hand on a stop"
        );
    }

    /// The list a chat reads and the two allow-lists say the same names, head-api's own first.
    #[test]
    fn the_verb_list_is_the_two_allow_lists_and_nothing_else() {
        let listed: Vec<&str> = VERB_DOCS.iter().map(|d| d.verb).collect();
        let mut allowed: Vec<&str> = CHAT_HEAD_VERBS
            .iter()
            .copied()
            .chain(CHAT_VERBS.iter().copied())
            .collect();
        allowed.sort_unstable();
        let mut sorted = listed.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, allowed);
        let mut own = listed[..CHAT_HEAD_VERBS.len()].to_vec();
        own.sort_unstable();
        assert_eq!(own, CHAT_HEAD_VERBS);
        assert_eq!(listed.first(), Some(&"compact"));
        for d in VERB_DOCS {
            assert!(!d.about.is_empty() && !d.about.contains('\n'), "{}", d.verb);
        }
    }

    /// A verb is the daemon's, head-api's own, or refused by name; any other path under the
    /// sessions prefix is not a verb route.
    #[test]
    fn a_verb_is_the_daemon_s_head_api_s_or_refused_by_name() {
        assert_eq!(verb_allowed("effort"), Ok(false));
        assert_eq!(verb_allowed("compact"), Ok(true));
        for (verb, code) in [
            ("login", "verb_not_allowed"),
            ("gate", "verb_not_allowed"),
            ("restart", "verb_not_allowed"),
            ("frobnicate", "unknown_verb"),
        ] {
            assert_eq!(verb_allowed(verb).unwrap_err().0, code, "{verb}");
        }
        assert_eq!(
            session_verb_path("/v1/sessions/m@testbox/verbs"),
            Some(("m@testbox", "verbs"))
        );
        assert_eq!(
            session_verb_path("/v1/sessions/m@testbox/verb"),
            Some(("m@testbox", "verb"))
        );
        assert_eq!(session_verb_path(PATH_SESSIONS), None);
        assert_eq!(session_verb_path("/v1/sessions/m@testbox/other"), None);
    }

    /// The closed vocabulary of a replay. A row kind this build does not name has no item, so a
    /// secret request — whose answer the daemon routes to a person and strips from what the model
    /// sees — cannot be replayed, and neither can anything a newer daemon records. This is the
    /// guarantee the HTTP route cannot express: the scripted daemon has no secret ask, and the
    /// `SecretRequested` row is scrubbed from the live stream before it ever reaches head-api.
    #[test]
    fn a_history_row_kind_this_build_does_not_read_is_not_replayed() {
        let secret = json!({"parts": [{"kind": "text", "text": "a secret was asked for"}]});
        for kind in [
            "secret_requested",
            "reasoning",
            "system",
            "offer",
            "segment_mark",
            "",
            "NOTICE",
        ] {
            assert_eq!(history_role(kind, &secret), None, "{kind}");
        }
        assert_eq!(
            history_role(
                "user",
                &json!({"speaker": "operator", "parts": [{"kind": "text", "text": "hello"}]})
            ),
            Some("user")
        );
        assert_eq!(
            history_role(
                "user",
                &json!({"speaker": "agent", "parts": [{"kind": "text", "text": "asked: which one?\noptions offered:\n- a\n- b"}]})
            ),
            Some("card")
        );
        assert_eq!(
            history_role(
                "user",
                &json!({"speaker": "agent", "parts": [{"kind": "text", "text": "a relayed message"}]})
            ),
            Some("notice")
        );
        assert_eq!(
            history_role("assistant", &json!({"text": "done", "tool_calls": []})),
            Some("assistant")
        );
        assert_eq!(
            history_role(
                "assistant",
                &json!({"text": "", "tool_calls": [{"id": "c1", "name": "read"}]})
            ),
            None
        );
        assert_eq!(
            history_role(
                "tool_result",
                &json!({"name": "read", "outcome": {"outcome": "ok"}})
            ),
            Some("tool")
        );
        assert_eq!(
            history_role(
                "tool_result",
                &json!({"name": "ask_user_question", "outcome": {"outcome": "ok"}})
            ),
            None
        );
        assert_eq!(
            history_role(
                "notice",
                &json!({"kind": "monitor", "text": "the build finished"})
            ),
            Some("notice")
        );
    }

    /// A notice item says what it is: a monitor note, one room message, a held digest of several.
    /// The room's facts ride as their own keys, built from the lines the daemon really writes.
    #[test]
    fn a_history_notice_says_what_it_is_and_a_room_message_keeps_its_facts() {
        // Built from its wire JSON: `bridge` names the room's message only as a wire type.
        let said = |seq: u64, room: &str, author: &str, text: &str| {
            serde_json::from_value::<letibot_room::Message>(json!({
                "seq": seq, "ts": 10, "room": room, "author": author, "kind": "session",
                "text": text,
            }))
            .expect("a room message")
        };
        let agent = |text: String| TranscriptItem::User {
            parts: vec![UserPart::Text { text }],
            speaker: letibot_transcript::Speaker::Agent,
        };
        let one =
            said(41, "host", "cc@rano", "gate is green\n\nlanding now").delivered(false, 4000);
        let digest = [
            letibot_harnessd::delivery::meanwhile_room(2),
            said(42, "project/abc", "darwin@lab2x1", "first").delivered(false, 4000),
            said(43, "dm", "operator@lab2x1", "second").delivered(true, 4000),
        ]
        .join("\n\n");
        let monitor = TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Monitor,
            text: "[monitor] beyond the ask: deleted a branch: git branch -D stale".into(),
            facts: None,
        };
        let rows: Vec<RowJson> = [
            ("user", agent(one)),
            ("user", agent(digest)),
            ("notice", monitor),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (kind, item))| {
            let json = serde_json::to_string(&item).unwrap();
            (i as u32, format!("r{i}"), kind.to_string(), json, 5)
        })
        .collect();
        let items = history_items("t", 0, &rows, 0, rows.len());
        assert_eq!(items.len(), 3);
        for it in &items {
            assert_eq!(it["role"], "notice");
        }

        assert_eq!(items[0]["of"], "room");
        assert_eq!(
            items[0]["messages"],
            json!([{"room": "host", "from": "cc@rano", "seq": 41, "text": "gate is green\n\nlanding now"}])
        );
        // The item's own cursor is untouched by the message's chat seq.
        assert_eq!(items[0]["seq"], 0);

        assert_eq!(items[1]["of"], "meanwhile");
        assert_eq!(
            items[1]["messages"],
            json!([
                {"room": "project/abc", "from": "darwin@lab2x1", "seq": 42, "text": "first"},
                {"room": "dm", "from": "operator@lab2x1", "seq": 43, "text": "second"},
            ])
        );

        assert_eq!(items[2]["of"], "monitor");
        assert!(items[2].get("messages").is_none());
        assert!(
            items[2]["text"]
                .as_str()
                .unwrap()
                .starts_with("[monitor] beyond the ask")
        );
    }

    fn said(speaker: letibot_transcript::Speaker, text: &str) -> TranscriptItem {
        TranscriptItem::User {
            parts: vec![UserPart::Text { text: text.into() }],
            speaker,
        }
    }

    fn op(text: &str) -> TranscriptItem {
        said(letibot_transcript::Speaker::Operator, text)
    }

    fn agent(text: &str) -> TranscriptItem {
        said(letibot_transcript::Speaker::Agent, text)
    }

    fn call(text: &str, tool: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: format!("call-{tool}"),
                name: tool.into(),
                arguments: "{}".into(),
            }],
            truncated: false,
        }
    }

    fn answered(text: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: Vec::new(),
            truncated: false,
        }
    }

    fn result(tool: &str) -> TranscriptItem {
        TranscriptItem::ToolResult {
            call_id: format!("call-{tool}"),
            name: tool.into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "ok".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        }
    }

    fn thought(text: &str) -> TranscriptItem {
        TranscriptItem::Reasoning {
            text: text.into(),
            field: letibot_transcript::ReasoningField::ReasoningContent,
            truncated: false,
        }
    }

    fn monitor(text: &str) -> TranscriptItem {
        TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Monitor,
            text: text.into(),
            facts: None,
        }
    }

    /// An offer's stored row carries its card over the history and the live row, and the metadata
    /// is beside `text`, never in it.
    #[test]
    fn an_offer_row_carries_its_card_and_the_take_up_mark() {
        let line = "[skill offer] `rust-skills` looks relevant to what you are doing now.";
        let offer = letibot_transcript::offer::Offered {
            offer: letibot_transcript::OfferKind::Skill,
            target: "rust-skills".into(),
            title: "skill offered: rust-skills (0.41)".into(),
            score: 0.41,
            body: "Run clippy.".into(),
        }
        .row(line.into());
        let load = TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "c1".into(),
                name: "skill".into(),
                arguments: r#"{"action":"load","name":"rust-skills"}"#.into(),
            }],
            truncated: false,
        };
        let card = |mark: Value| {
            json!({"kind": "skill", "target": "rust-skills",
                "title": "skill offered: rust-skills (0.41)", "score": 0.41,
                "body": "Run clippy.", "mark": mark})
        };

        let before = stored(std::slice::from_ref(&offer));
        let items = history_items("t", 0, &before, 0, before.len());
        assert_eq!(items[0]["role"], "notice");
        assert_eq!(items[0]["of"], "offer");
        assert_eq!(items[0]["text"], line);
        assert_eq!(items[0]["offer"], card(Value::Null));

        let after = stored(&[offer.clone(), load]);
        let items = history_items("t", 0, &after, 0, after.len());
        assert_eq!(items[0]["offer"], card(json!("loaded")));

        let live = live_row("t.0", &offer, 5, None, false).expect("a live row");
        assert_eq!(live["of"], "offer");
        assert_eq!(live["offer"], card(Value::Null));
    }

    const ROOM: &str = "#12 [project] from dead (say) to all\n\nthe gate is green";

    /// A transcript as the store holds it: one row per item, `(seq, id, kind, json, ts)`.
    fn stored(items: &[TranscriptItem]) -> Vec<RowJson> {
        items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let json = serde_json::to_string(item).unwrap();
                (
                    i as u32,
                    format!("r{i}"),
                    letibot_tokencore::store::item_kind(item).to_string(),
                    json,
                    5,
                )
            })
            .collect()
    }

    /// A transcript replayed as one page.
    fn replay(items: &[TranscriptItem]) -> Vec<Value> {
        let rows = stored(items);
        history_items("t", 0, &rows, 0, rows.len())
    }

    /// `(seq, turn_id, wake)` of each replayed item: the turn it belongs to, and whether it is
    /// the row that opened a wake turn.
    fn turns(items: &[Value]) -> Vec<(u64, Option<String>, bool)> {
        items
            .iter()
            .map(|i| {
                (
                    i["seq"].as_u64().unwrap(),
                    i["turn_id"].as_str().map(str::to_string),
                    i["wake"].as_bool().unwrap_or(false),
                )
            })
            .collect()
    }

    /// The rano sequence (`tui-letichat-divergence.md`, rows 885-924): the operator's turn, a
    /// restart, then wake turn after wake turn - a held batch or a room message, a thought,
    /// "Standing by.", the monitor's note. Each wake is its own turn, named by the row that woke
    /// it, and only that row says `wake`. Four turns, where the old reading gave all of them the
    /// operator's.
    #[test]
    fn a_wake_turn_opens_its_own_turn_after_a_finished_answer() {
        let rows = [
            op("check the scroll"),
            call("looking", "read"),
            result("read"),
            answered("the scroll is fine"),
            agent("[restart] The daemon restarted (down 4s). Restored:"),
            agent("[meanwhile] 2 room messages while you were idle:"),
            agent(ROOM),
            thought("nothing is owed"),
            answered("Standing by."),
            monitor("[monitor] beyond the ask: wrote /tmp/x outside the worktree"),
            agent(ROOM),
            thought("still nothing"),
            answered("Standing by."),
            monitor("[monitor] beyond the ask: wrote /tmp/x outside the worktree"),
        ];
        let items = replay(&rows);
        // A thought is not replayed (the kind has no item), so the seqs skip 7 and 11.
        assert_eq!(
            turns(&items),
            vec![
                (0, Some("t#0".into()), false),
                (1, Some("t#0".into()), false),
                (2, Some("t#0".into()), false),
                (3, Some("t#0".into()), false),
                (4, Some("t#4".into()), true),
                (5, Some("t#5".into()), true),
                (6, Some("t#5".into()), false),
                (8, Some("t#5".into()), false),
                (9, Some("t#5".into()), false),
                (10, Some("t#10".into()), true),
                (12, Some("t#10".into()), false),
                (13, Some("t#10".into()), false),
            ]
        );
        // The key is additive: only a wake's opener carries `wake`, and it is `true`.
        assert_eq!(
            items
                .iter()
                .filter(|i| i.get("wake").is_some())
                .map(|i| (i["seq"].as_u64().unwrap(), i["wake"].clone()))
                .collect::<Vec<_>>(),
            vec![(4, json!(true)), (5, json!(true)), (10, json!(true))]
        );
    }

    /// A delivery that lands inside a running turn stays in that turn - the operator's or a
    /// wake's - and a batch the operator's own turn opens with is the operator's.
    #[test]
    fn a_delivery_inside_a_running_turn_keeps_the_current_turn() {
        let rows = [
            op("check"),
            call("looking", "read"),
            agent("[meanwhile] Finished while you were working:\n\n[job] j1 done"),
            result("read"),
            answered("done"),
            agent(ROOM),
            call("reading again", "read"),
            agent(ROOM),
            result("read"),
            answered("done again"),
            op("and once more"),
            agent("[meanwhile] Finished while you were working:\n\n[job] j2 done"),
            answered("done the last"),
        ];
        assert_eq!(
            turns(&replay(&rows)),
            vec![
                (0, Some("t#0".into()), false),
                (1, Some("t#0".into()), false),
                (2, Some("t#0".into()), false),
                (3, Some("t#0".into()), false),
                (4, Some("t#0".into()), false),
                (5, Some("t#5".into()), true),
                (6, Some("t#5".into()), false),
                (7, Some("t#5".into()), false),
                (8, Some("t#5".into()), false),
                (9, Some("t#5".into()), false),
                (10, Some("t#10".into()), false),
                (11, Some("t#10".into()), false),
                (12, Some("t#10".into()), false),
            ]
        );
    }

    /// The other ways a turn is read: a question's answer is the card's note and not a prompt, a
    /// peer's row after a finished answer wakes the session as an agent's does, an answer cut
    /// short still closes its turn (the daemon's own reading, `restart::open_turn_began`), a
    /// reseat opens what follows it, and rows before any prompt belong to no turn.
    #[test]
    fn an_answer_is_not_a_prompt_and_a_cut_answer_closes_its_turn() {
        let rows = [
            op("start a question"),
            agent("asked: which one?\noptions offered:\n- a\n- b"),
            op("a"),
            answered("using a"),
            said(
                letibot_transcript::Speaker::Peer {
                    from: "cc@rano".into(),
                },
                "the gate is green, land it",
            ),
            answered("landing"),
            op("and cut this one"),
            TranscriptItem::Assistant {
                text: "half a sen".into(),
                tool_calls: Vec::new(),
                truncated: true,
            },
            agent(
                "[reseat] The person re-seated this conversation with `/reseat`: the conversation was \
                 compacted.",
            ),
            agent(ROOM),
            answered("carrying on"),
        ];
        assert_eq!(
            turns(&replay(&rows)),
            vec![
                (0, Some("t#0".into()), false),
                (1, Some("t#0".into()), false),
                (3, Some("t#0".into()), false),
                (4, Some("t#4".into()), true),
                (5, Some("t#4".into()), false),
                (6, Some("t#6".into()), false),
                (7, Some("t#6".into()), false),
                (8, Some("t#8".into()), true),
                (9, Some("t#9".into()), true),
                (10, Some("t#9".into()), false),
            ]
        );

        let header = [
            agent("[restart] The daemon restarted (down 4s). Nothing was running."),
            agent(ROOM),
            answered("Standing by."),
        ];
        assert_eq!(
            turns(&replay(&header)),
            vec![(0, None, false), (1, None, false), (2, None, false),],
            "rows before any prompt belong to no turn"
        );
    }

    /// A page read from its middle names the turn each row belongs to: the rows before `scan` are
    /// read for the boundary and not emitted, as they always were.
    #[test]
    fn a_page_opens_inside_a_wake_turn_keeps_its_turn() {
        let rows = [
            op("check"),
            answered("fine"),
            agent(ROOM),
            answered("Standing by."),
        ];
        let page = history_items("t", 0, &stored(&rows), 3, 1);
        assert_eq!(
            turns(&page),
            vec![(3, Some("t#2".into()), false)],
            "{page:#?}"
        );
    }

    /// One stored row as the daemon announces it, with its body: what a head on the hub reads.
    fn appended(item_id: &str, item: TranscriptItem) -> SessionEvent {
        SessionEvent::TranscriptAppended {
            item_id: item_id.into(),
            kind: letibot_tokencore::store::item_kind(&item).to_string(),
            ledger_head: "beef".into(),
            item: Some(Box::new(item)),
            body_bytes: 0,
        }
    }

    /// `(seq, turn_id, wake)` of every `event: row` a stream carried. The HTTP head ends in
    /// `\r\n\r\n` and the events in `\n\n`, so the head is taken off first.
    fn streamed_rows(bytes: &str) -> Vec<(u64, Option<String>, bool)> {
        let items: Vec<Value> = bytes
            .replace("\r\n", "\n")
            .split("\n\n")
            .filter_map(|block| block.strip_prefix("event: row\n"))
            .filter_map(|rest| rest.strip_prefix("data: "))
            .map(|json| serde_json::from_str(json).expect("a row item"))
            .collect();
        turns(&items)
    }

    /// The live stream reads the turn as the replay does. A follow attached after the operator's
    /// turn - its rows are in the attach snapshot - sees the session woken twice: a held batch,
    /// "Standing by.", a room line, "Standing by.". Each `row` event carries the turn history
    /// will give it tomorrow: the row that wakes opens a turn and says `wake`, and a row inside a
    /// wake keeps that wake's turn.
    #[test]
    fn a_follow_streams_each_wake_as_its_own_turn() {
        use letibot_sessionlog::registry::{Registry, SessionWiring};
        let dir = std::env::temp_dir().join(format!("head-api-wake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("s.sock");
        let registry = Registry::new();
        registry
            .create("s-1", "", SessionWiring::default())
            .expect("a session");
        let served = letibot_sessionlog::server::serve_registry(registry.clone(), &socket)
            .expect("the socket binds");
        let hub = registry.get("s-1").expect("the hub");
        let operator = [
            op("check"),
            call("looking", "read"),
            result("read"),
            answered("fine"),
        ];
        for (seq, item) in operator.into_iter().enumerate() {
            hub.publish(appended(&format!("s-1.{seq}"), item));
        }
        let mut live = attach_live(&socket, "s-1", "head-api-tests:follow").expect("attaches");
        assert_eq!(
            live.turn.as_deref(),
            Some("s-1#0"),
            "the snapshot's operator prompt names the turn"
        );
        assert_eq!(live.boundary, Boundary::Answer);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut reader = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut writer, _) = listener.accept().unwrap();
        let server = Server::new(
            Vec::new(),
            dir.join("nowhere.db"),
            dir.clone(),
            "box".into(),
        );

        let waker = hub.clone();
        let teller = std::thread::spawn(move || {
            let wakes = [
                agent("[meanwhile] Finished while you were working:\n\n[job] j1 done"),
                answered("Standing by."),
                agent(ROOM),
                answered("Standing by."),
            ];
            for (seq, item) in wakes.into_iter().enumerate() {
                waker.publish(appended(&format!("s-1.{}", seq + 4), item));
            }
            waker.publish(letibot_sessionlog::testing::turn_finished("t-wake"));
        });
        let mut emitter = Emitter::new(&mut writer, true, "s-1@box");
        let end = follow_turn(&mut emitter, &mut live, &server, "s-1", &dir, None);
        drop(writer);
        let mut bytes = String::new();
        std::io::Read::read_to_string(&mut reader, &mut bytes).unwrap();
        teller.join().unwrap();
        assert!(
            matches!(end, FollowEnd::Ended),
            "the stream ended at the turn's end"
        );
        assert_eq!(
            streamed_rows(&bytes),
            vec![
                (4, Some("s-1#4".into()), true),
                (6, Some("s-1#6".into()), true),
            ],
            "{bytes}"
        );
        drop(served);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn card(kind: &str) -> PendingCard {
        PendingCard {
            req_id: "r1".into(),
            kind: kind.into(),
            value: None,
            advice: None,
            summary: "which database?".into(),
            target: String::new(),
            options: vec![
                CardOption {
                    option_id: "allow_once".into(),
                    label: "Allow this one".into(),
                    kind: "allow_once".into(),
                },
                CardOption {
                    option_id: "allow_always".into(),
                    label: "Always allow `read`".into(),
                    kind: "allow_always".into(),
                },
                CardOption {
                    option_id: "deny".into(),
                    label: "Deny".into(),
                    kind: "reject_once".into(),
                },
            ],
            choices: vec!["postgres".into(), "sqlite".into()],
            options_note: String::new(),
            because: "the schema depends on it".into(),
            owner: CardOwner::Session,
        }
    }

    #[test]
    fn a_token_file_is_one_label_and_one_token_per_line() {
        let dir = std::env::temp_dir().join(format!("head-api-tokens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokens");
        let joined = "s3cret-two-0123456789abcdef0123456789";
        std::fs::write(
            &path,
            format!("# comment\nalice s3cret-one\nphone:{joined}\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let tokens = read_tokens(&path).expect("two tokens");
        assert_eq!(tokens[0].label, "alice");
        assert_eq!(tokens[1].label, "phone");
        assert_eq!(tokens[0].token, "s3cret-one");
        assert_eq!(tokens[0].created, None);
        let server = Server::new(
            tokens,
            PathBuf::from("/nowhere.db"),
            PathBuf::from("/nowhere"),
            "box".into(),
        );
        assert_eq!(server.authorize(joined).as_deref(), Some("phone"));
        assert_eq!(server.authorize("not-a-token"), None);
        assert_eq!(server.authorize(""), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A one-field line whose token is short is a label typed by mistake, not a token: the file
    /// is refused, the line is named and the would-be token is not.
    #[test]
    fn a_short_joined_label_token_line_is_refused() {
        let path = Path::new("/nowhere/tokens");
        let why = parse_tokens(path, "alice s3cret-one\nlibrechat:kidword\n", false)
            .expect_err("a short joined token is not a line");
        assert!(why.contains(":2:"), "{why}");
        assert!(!why.contains("kidword"), "a token reached an error: {why}");
        let long = format!("librechat:kid{}", "x".repeat(32));
        let tokens = parse_tokens(path, &long, false).expect("a long joined token");
        assert_eq!(tokens[0].label, "librechat");
    }

    /// A server on loopback under `limits`, with one owner token `tok-own`.
    fn serve_limited(limits: ConnLimits) -> std::net::SocketAddr {
        let server = Arc::new(
            Server::new(
                vec![Token {
                    label: "alice".into(),
                    token: "tok-own".into(),
                    created: None,
                    owner: true,
                    scopes: None,
                    shares: Vec::new(),
                }],
                PathBuf::from("/nowhere.db"),
                PathBuf::from("/nowhere"),
                "box".into(),
            )
            .with_limits(limits),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || serve(listener, server));
        addr
    }

    /// Send `bytes` and read whatever comes back until the server closes or 5 s pass.
    fn exchange(addr: std::net::SocketAddr, bytes: &[u8]) -> (String, Duration) {
        use std::io::Read;
        let mut c = TcpStream::connect(addr).expect("connect");
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let at = Instant::now();
        c.write_all(bytes).unwrap();
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out);
        (String::from_utf8_lossy(&out).into_owned(), at.elapsed())
    }

    /// A body the client only claims is not waited for, or allocated, before the bearer is
    /// checked: a wrong token is refused at once.
    #[test]
    fn a_claimed_body_is_not_read_before_the_bearer() {
        let addr = serve_limited(ConnLimits::default());
        let (said, took) = exchange(
            addr,
            b"POST /v1/sessions/x/blobs HTTP/1.1\r\nAuthorization: Bearer wrong\r\n\
              Content-Length: 67108864\r\n\r\n",
        );
        assert!(said.starts_with("HTTP/1.1 401"), "{said}");
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    /// A route that needs no bearer takes a small body only.
    #[test]
    fn a_route_without_a_bearer_takes_a_small_body_only() {
        let addr = serve_limited(ConnLimits::default());
        let (said, _) = exchange(
            addr,
            format!(
                "POST {PATH_PAIR_START} HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                PRE_AUTH_BODY + 1
            )
            .as_bytes(),
        );
        assert!(said.starts_with("HTTP/1.1 413"), "{said}");
    }

    /// A body past the pre-bearer cap is read once the bearer is good.
    #[test]
    fn a_larger_body_is_read_after_the_bearer() {
        let addr = serve_limited(ConnLimits::default());
        let body = format!(
            "{{\"model\":\"nobody@box\",\"req_id\":\"r\",\"pad\":\"{}\"}}",
            "x".repeat(PRE_AUTH_BODY * 2)
        );
        let (said, _) = exchange(
            addr,
            format!(
                "POST {PATH_CARDS_ANSWER} HTTP/1.1\r\nAuthorization: Bearer tok-own\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
        assert!(
            !said.starts_with("HTTP/1.1 413") && !said.starts_with("HTTP/1.1 401"),
            "{said}"
        );
        assert!(said.starts_with("HTTP/1.1 "), "{said}");
    }

    /// A head that trickles in is cut off at the deadline, not at the last byte's idle time.
    #[test]
    fn a_slow_head_is_cut_off_at_its_deadline() {
        use std::io::Read;
        let addr = serve_limited(ConnLimits {
            read: Duration::from_millis(400),
            ..ConnLimits::default()
        });
        let mut c = TcpStream::connect(addr).expect("connect");
        c.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let at = Instant::now();
        let mut out = Vec::new();
        for b in
            b"GET /v1/models HTTP/1.1\r\nX-Slow: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".iter()
        {
            if c.write_all(&[*b]).is_err() {
                break;
            }
            let mut buf = [0u8; 256];
            if let Ok(n) = c.read(&mut buf) {
                out.extend_from_slice(&buf[..n]);
                break;
            }
        }
        let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = c.read_to_end(&mut out);
        let said = String::from_utf8_lossy(&out);
        assert!(said.starts_with("HTTP/1.1 408"), "{said}");
        assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
    }

    /// Connections that have not shown a bearer are bounded: one over the bound is closed unread,
    /// and the slots come back when those connections end.
    #[test]
    fn connections_without_a_bearer_are_bounded() {
        use std::io::Read;
        let addr = serve_limited(ConnLimits {
            pre_auth: 2,
            read: Duration::from_millis(800),
            ..ConnLimits::default()
        });
        let idle: Vec<TcpStream> = (0..2)
            .map(|_| TcpStream::connect(addr).expect("connect"))
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        let mut over = TcpStream::connect(addr).expect("connect");
        over.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = over.write_all(b"GET /v1/models HTTP/1.1\r\n\r\n");
        let mut out = Vec::new();
        let _ = over.read_to_end(&mut out);
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        // The two idle ones time out; a new connection is served again.
        std::thread::sleep(Duration::from_millis(1500));
        let (said, _) = exchange(addr, b"GET /v1/models HTTP/1.1\r\n\r\n");
        assert!(said.starts_with("HTTP/1.1 401"), "{said}");
        drop(idle);
    }

    /// A line without `owner` reaches only the sessions its `sessions=` names, and a card goes to
    /// the owner lines plus the account that drove the session while it still reaches it.
    #[test]
    fn a_line_without_owner_reaches_only_its_shares_and_gets_only_their_cards() {
        let text = "alice tok-a owner\nkid tok-k\nfriend tok-f scope=media:read sessions=s-1,two@box\n\
                    any tok-any sessions=*\n";
        let tokens = parse_tokens(Path::new("t"), text, false).expect("parses");
        assert_eq!(tokens[2].shares, vec!["s-1", "two@box"]);
        assert_eq!(
            tokens[2].scopes.as_deref(),
            Some(&["media:read".to_string()][..])
        );
        let server = Server::new(
            tokens,
            PathBuf::from("/nowhere.db"),
            PathBuf::from("/nowhere"),
            "box".into(),
        );
        assert!(server.reaches("alice", true, &["s-9"]));
        assert!(!server.reaches("kid", false, &["s-1", "one@box"]));
        assert!(server.reaches("friend", false, &["s-1"]));
        assert!(server.reaches("friend", false, &["s-2", "two@box"]));
        assert!(!server.reaches("friend", false, &["s-3", "three@box"]));
        assert!(server.reaches("any", false, &["s-3"]));

        // Nobody drove it: the owner lines only, never every token.
        assert_eq!(server.labels_for("s-1"), vec!["alice"]);
        // A sharing account drove it: the owner and that account.
        server.remember_request("s-1", "friend", "one@box");
        assert_eq!(server.labels_for("s-1"), vec!["alice", "friend"]);
        // An account that does not reach it drove it once: not that account.
        server.remember_request("s-3", "kid", "three@box");
        assert_eq!(server.labels_for("s-3"), vec!["alice"]);
        // The owner drove it: the owner's account, as before.
        server.remember_request("s-1", "alice", "one@box");
        assert_eq!(server.labels_for("s-1"), vec!["alice"]);
        // Written back, the shares survive the round trip.
        let dir = std::env::temp_dir().join(format!("tok-shares-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokens");
        write_token_file(&path, &server.tokens.snapshot()).unwrap();
        let again = read_tokens(&path).unwrap();
        assert_eq!(again[2].shares, vec!["s-1", "two@box"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A line may carry the date `/login chat` wrote third; a line without one has no date, and a
    /// token is still never named in an error.
    #[test]
    fn a_token_line_may_carry_its_date_third() {
        let dir = std::env::temp_dir().join(format!("head-api-dated-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokens");
        std::fs::write(&path, "librechat:alex tok-a 2026-12-21\nalice tok-b\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let tokens = read_tokens(&path).expect("two tokens");
        assert_eq!(tokens[0].label, "librechat:alex");
        assert_eq!(tokens[0].created.as_deref(), Some("2026-12-21"));
        assert_eq!(tokens[1].label, "alice");
        assert_eq!(tokens[1].created, None);
        // A fourth word other than `owner` is not a token line, and the refusal names the line,
        // never the token.
        std::fs::write(&path, "alice tok-b 2026-12-21 extra\n").unwrap();
        let why = read_tokens(&path).expect_err("a fourth word that is not owner is not a line");
        assert!(why.contains(":1:"), "{why}");
        assert!(!why.contains("tok-b"), "a token reached an error: {why}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A line may carry the `owner` marker after the optional date; the file is written back with
    /// it, and a line without it is not an owner.
    #[test]
    fn a_token_line_may_carry_the_owner_marker() {
        let dir = std::env::temp_dir().join(format!("head-api-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokens");
        std::fs::write(
            &path,
            "alice tok-a 2026-12-21 owner\nphone tok-b\nalex tok-c owner\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let tokens = read_tokens(&path).expect("three tokens");
        assert!(tokens[0].owner);
        assert_eq!(tokens[0].created.as_deref(), Some("2026-12-21"));
        assert!(!tokens[1].owner);
        assert!(tokens[2].owner);
        assert_eq!(tokens[2].created, None);
        write_token_file(&path, &tokens).expect("write the token file");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("alice tok-a 2026-12-21 owner\n"), "{text}");
        assert!(text.contains("phone tok-b\n"), "{text}");
        assert!(text.contains("alex tok-c owner\n"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The token book follows the file on disk - a line `/login chat` adds is accepted without
    /// a restart, a token `/logout chat` removes stops working at once, and a malformed edit keeps
    /// the last good list rather than answering 401 to everybody.
    #[test]
    fn the_token_file_is_reloaded_when_it_changes() {
        let dir = std::env::temp_dir().join(format!("head-api-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tokens");
        std::fs::write(&path, "alice tok-one\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let tokens = read_tokens(&path).unwrap();
        let server = Server::new(
            tokens,
            PathBuf::from("/nowhere.db"),
            PathBuf::from("/nowhere"),
            "box".into(),
        )
        .with_token_file(&path);
        assert_eq!(server.authorize("tok-one").as_deref(), Some("alice"));

        // An approval appends a line; the new token works with no restart.
        server
            .tokens
            .append("librechat:alex", "tok-two", "2026-12-21")
            .expect("append");
        assert_eq!(
            server.authorize("tok-two").as_deref(),
            Some("librechat:alex")
        );
        assert_eq!(server.authorize("tok-one").as_deref(), Some("alice"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("librechat:alex tok-two 2026-12-21"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the token file must stay private");
        }

        // A revoke takes the line out and the token stops working at once.
        let gone = server
            .tokens
            .remove_label("librechat:alex")
            .expect("revoke");
        assert_eq!(gone, vec!["librechat:alex".to_string()]);
        assert_eq!(server.authorize("tok-two"), None);
        assert_eq!(server.authorize("tok-one").as_deref(), Some("alice"));

        // A malformed edit keeps the last good list: a hand edit mid-save does not lock out
        // every head on the box.
        std::fs::write(&path, "not a token line at all\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(server.authorize("tok-one").as_deref(), Some("alice"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_state_file_holds_the_secret_privately() {
        let dir = std::env::temp_dir().join(format!("head-api-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("head-api.json");
        write_state_file(&path, "127.0.0.1:8792", Path::new("/x/tokens"), "op-secret")
            .expect("state");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["listen"], "127.0.0.1:8792");
        assert_eq!(v["token_file"], "/x/tokens");
        assert_eq!(v["operator_secret"], "op-secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_question_card_renders_its_numbered_choices_and_the_dock_hint() {
        let c = card("question");
        let block = describe_card(&c);
        assert!(
            block.contains("1. postgres") && block.contains("2. sqlite"),
            "{block}"
        );
        assert!(
            block.contains("Reply…") && block.contains("card dock"),
            "{block}"
        );
    }

    /// An advised card carries the oracle's verdict in the list and in the fence; one with
    /// no verdict carries no `advice` key at all.
    #[test]
    fn an_advised_card_carries_the_verdict_and_an_unadvised_one_carries_none() {
        let mut advised = open_card("adj-s-1-0001", "permission", 100, false);
        advised.advice = Some(ModelAdvice {
            consulted: true,
            would: "admit".into(),
            by: "qwen4".into(),
            basis: " the operator asked for the gate run ".into(),
            cites: vec![],
            unsure: None,
            latency_ms: 840,
        });
        let plain = open_card("adj-s-1-0002", "permission", 200, false);
        let cards = cards_json(&SeatNames::new("testbox"), "s-1", &[advised.clone(), plain]);
        let advice = &cards[0]["advice"];
        assert_eq!(advice["would"], "admit");
        assert_eq!(advice["by"], "qwen4");
        assert_eq!(advice["basis"], "the operator asked for the gate run");
        assert_eq!(
            advice["cites"],
            json!([]),
            "an empty list is said, not dropped"
        );
        assert_eq!(advice["consulted"], true);
        assert_eq!(advice["latency_ms"], 840);
        assert!(cards[1].get("advice").is_none());
        let names = SeatNames::new("testbox");
        let card = card_from_open(&advised, "s-1", &names).expect("an own card");
        let contract = card_contract(&card);
        assert_eq!(contract["advice"]["would"], "admit");
        letibot_wire::contract::check("CardFence", &contract).expect("the wire's card shape");
    }

    /// The dock lists this session's own cards and the board question relayed here, oldest
    /// first, each saying whose it is; a peer's card stays out. An own permission card lists its
    /// `allow_always` rung with `kind` and `rule` and carries no `allow_always_hidden`; a board card
    /// keeps the field.
    #[test]
    fn the_cards_list_is_the_own_cards_and_the_board_question_oldest_first() {
        let open = vec![
            open_card("q-s-1-0002", "question", 200, false),
            open_card("relay-ask:cc@x:abc", "question", 50, true),
            open_card("adj-s-1-0001", "permission", 100, false),
            open_card("adj-s-2-0001", "permission", 10, false),
        ];
        let cards = cards_json(&SeatNames::new("testbox"), "s-1", &open);
        let ids: Vec<&str> = cards
            .iter()
            .map(|c| c["req_id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec!["relay-ask:cc@x:abc", "adj-s-1-0001", "q-s-1-0002"],
            "the dock's, oldest first"
        );
        let board = &cards[0];
        assert_eq!(board["owner"], "board");
        assert_eq!(board["seat"], "cc@artifacts");
        assert_eq!(board["board_row"], "row");
        assert_eq!(board["title"], "Board question from cc@artifacts");
        assert_eq!(board["allow_always_hidden"], true);
        let permission = &cards[1];
        assert_eq!(permission["kind"], "permission");
        assert_eq!(permission["title"], "The session needs permission");
        assert_eq!(permission["owner"], "session");
        assert!(permission.get("seat").is_none());
        assert_eq!(permission["body"], "which database?");
        assert_eq!(permission["free_reply"], false);
        assert!(permission.get("allow_always_hidden").is_none());
        assert_eq!(permission["created_ms"], 100);
        let choices: Vec<&str> = permission["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["label"].as_str().unwrap())
            .collect();
        assert_eq!(
            choices,
            vec!["Allow this one", "Always allow `read`", "Deny"],
            "the allow_always rung is a normal choice"
        );
        assert_eq!(permission["choices"][0]["index"], 1);
        assert_eq!(
            permission["choices"][1]["index"], 2,
            "the rung's own number"
        );
        assert_eq!(permission["choices"][1]["kind"], "allow_always");
        assert_eq!(permission["choices"][1]["rule"], "read");
        assert!(permission["choices"][0].get("kind").is_none());
        assert_eq!(permission["choices"][2]["index"], 3);
        let question = &cards[2];
        assert_eq!(question["kind"], "question");
        assert_eq!(question["title"], "The session asks a question");
        assert_eq!(question["owner"], "session");
        assert_eq!(question["free_reply"], true);
        assert!(question.get("allow_always_hidden").is_none());
        assert_eq!(question["choices"][1]["index"], 2);
        assert_eq!(question["choices"][1]["label"], "sqlite");
    }

    /// A board card keeps the old shape: `allow_always` stays hidden from the list and disabled in
    /// the fence, and its markdown still says the rung is a TUI head's.
    #[test]
    fn a_board_permission_card_keeps_allow_always_hidden() {
        let d = open_card("relay-ask:cc@x:abc", "permission", 50, true);
        let cards = cards_json(&SeatNames::new("testbox"), "s-1", std::slice::from_ref(&d));
        let card = &cards[0];
        assert_eq!(card["owner"], "board");
        assert_eq!(card["allow_always_hidden"], true);
        let labels: Vec<&str> = card["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["label"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            vec!["Allow this one", "Deny"],
            "allow_always hidden"
        );
        let board = card_from_open(&d, "s-1", &SeatNames::new("testbox")).expect("a board card");
        let fence = fenced(&card_block(&board), CARD_FENCE);
        assert_eq!(fence["options"][1]["option_id"], "allow_always");
        assert_eq!(fence["options"][1]["disabled"], true);
        assert!(fence["options"][1].get("rule").is_none());
        assert!(describe_card(&board).contains("only answerable from a TUI head"));
    }

    /// Whose card it is, one reading. Only this session's own (`adj-<session>-`, `q-<session>-`,
    /// no `subagent`) streams into a chat; a board question joins it in the dock; a child's card and
    /// a peer's are nowhere in a chat.
    #[test]
    fn a_card_is_known_by_its_id_and_its_subagent() {
        let own = owner_of(&SeatNames::new("testbox"), "s-1", "adj-s-1-0001", None);
        assert_eq!(own, CardOwner::Session);
        assert!(own.streams_into_chat() && own.the_dock_shows());
        assert_eq!(
            owner_of(&SeatNames::new("testbox"), "s-1", "q-s-1-0001", None),
            CardOwner::Session
        );
        let board = owner_of(
            &SeatNames::new("testbox"),
            "s-1",
            "seat-ask:cc@proj:abc",
            None,
        );
        assert_eq!(
            board,
            CardOwner::Board {
                seat: "a seat on testbox".into(),
                seat_id: String::new(),
                board_row: String::new(),
            }
        );
        assert!(!board.streams_into_chat() && board.the_dock_shows());
        let child = SubagentAsk {
            handle: "cc@child".into(),
            ..Default::default()
        };
        let elsewhere = owner_of(
            &SeatNames::new("testbox"),
            "s-1",
            "q-s-1-0001",
            Some(&child),
        );
        assert_eq!(elsewhere, CardOwner::Elsewhere);
        assert!(!elsewhere.streams_into_chat() && !elsewhere.the_dock_shows());
        assert_eq!(
            owner_of(&SeatNames::new("testbox"), "s-1", "adj-s-2-0001", None),
            CardOwner::Elsewhere
        );
        assert_eq!(
            owner_of(&SeatNames::new("testbox"), "s-1", "q-s-2-0001", None),
            CardOwner::Elsewhere
        );
        assert_eq!(
            owner_of(
                &SeatNames::new("testbox"),
                "s-1",
                "relay-ask:s-2:abc",
                Some(&child)
            ),
            CardOwner::Board {
                seat: "cc@child".into(),
                seat_id: "cc@child".into(),
                board_row: String::new(),
            }
        );
    }

    /// A roster that knows some seats and counts its asks: what the room's `who` answer says.
    struct TestRoster {
        names: Vec<(&'static str, &'static str)>,
        asks: std::sync::atomic::AtomicUsize,
    }

    impl SeatRoster for TestRoster {
        fn name_of(&self, seat_id: &str) -> Option<String> {
            self.asks.fetch_add(1, Ordering::SeqCst);
            self.names
                .iter()
                .find(|(id, _)| *id == seat_id)
                .map(|(_, name)| name.to_string())
        }
    }

    /// A board question's card, open as the daemon's relay left it: the asking seat's id in its
    /// `subagent`, as `seat_asks::card` writes it.
    fn board_card(req_id: &str, seat: &str, asked_ts: u64) -> OpenDecision {
        let mut d = open_card(req_id, "question", asked_ts, true);
        d.subagent
            .as_mut()
            .expect("a board ask names its seat")
            .handle = seat.into();
        d
    }

    /// A board card's `seat` reads the way `room_who` prints the seat - its nick at its box - and
    /// the title, the fence and the fallback agree; the raw id stays in `seat_id`. The room is asked
    /// once per seat however many cards name it, and without a roster the id is drawn short at its box.
    #[test]
    fn list_read_marks_decode_each_room_after_the_pairs_are_split() {
        assert_eq!(
            list_read_marks("/v1/rooms?read=host%3A12%2Cproject%252Fabc%3A40"),
            vec![("host".to_string(), 12), ("project/abc".to_string(), 40)]
        );
        assert_eq!(
            list_read_marks("/v1/rooms?read=host:3,project/abc:4"),
            vec![("host".to_string(), 3), ("project/abc".to_string(), 4)]
        );
        assert!(list_read_marks("/v1/rooms").is_empty());
    }

    #[test]
    fn a_board_cards_seat_is_what_the_room_calls_it_and_the_id_drawn_short_without_one() {
        const SEAT: &str = "box1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
        const UNKNOWN: &str = "box1/cc-bbbb-0000-0000-0000-000000000000";
        let roster = Arc::new(TestRoster {
            names: vec![(SEAT, "letibot@box1"), ("box1/s-1", "worker@box1")],
            asks: std::sync::atomic::AtomicUsize::new(0),
        });
        let names = SeatNames::with_roster("here", Some(roster.clone() as Arc<dyn SeatRoster>));
        let open = vec![
            open_card("adj-s-1-0001", "permission", 10, false),
            board_card("seat-ask:box1/cc-aaaa:1", SEAT, 50),
            board_card("relay-ask:box1/cc-bbbb:2", UNKNOWN, 60),
        ];
        let cards = cards_json(&names, "s-1", &open);
        assert_eq!(cards.len(), 3, "{cards:?}");
        assert_eq!(cards[0]["owner"], "session", "oldest first: {cards:?}");
        assert_eq!(cards[1]["owner"], "board");
        assert_eq!(cards[1]["seat"], "letibot@box1", "{}", cards[1]);
        assert_eq!(cards[1]["seat_id"], SEAT, "{}", cards[1]);
        assert_eq!(cards[1]["title"], "Board question from letibot@box1");
        // A seat the roster does not hold keeps its id's short form, never a raw one.
        assert_eq!(cards[2]["seat"], "…00000000@box1", "{}", cards[2]);
        assert_eq!(cards[2]["seat_id"], UNKNOWN);
        assert_eq!(cards[2]["title"], "Board question from …00000000@box1");
        // The push's fence and fallback say the same; the raw id is in `seat_id` and nowhere else.
        let card = card_from_open(&open[1], "s-1", &names).expect("the dock's");
        let block = card_block(&card);
        let fenced = fenced(&block, CARD_FENCE);
        assert_eq!(fenced["seat"], "letibot@box1");
        assert_eq!(fenced["seat_id"], SEAT);
        assert_eq!(fenced["title"], "Board question from letibot@box1");
        let fallback = block.split(FALLBACK_START).nth(1).unwrap_or("");
        assert!(
            fallback.contains("**Board question from `letibot@box1`**"),
            "{fallback}"
        );
        assert!(
            !fallback.contains("cc-2e4a9c1b") && !fallback.contains(SEAT),
            "the raw seat id reached the fallback: {fallback}"
        );
        // One ask per seat: the list's filter, its row and the push read the same answer.
        assert_eq!(
            roster.asks.load(Ordering::SeqCst),
            2,
            "asked once per seat, not once per card"
        );
        // A bare nick from the room gets its box from the id; a name that still is the id, or a
        // room that does not answer, says nothing.
        let bare = Arc::new(TestRoster {
            names: vec![(SEAT, "letibot"), (UNKNOWN, UNKNOWN), ("box1/s-1", "")],
            asks: std::sync::atomic::AtomicUsize::new(0),
        });
        let names = SeatNames::with_roster("here", Some(bare as Arc<dyn SeatRoster>));
        assert_eq!(names.printed(SEAT), "letibot@box1");
        assert_eq!(names.printed(UNKNOWN), "…00000000@box1");
        assert_eq!(names.printed("box1/s-1"), "s-1@box1");
        // Without a roster: the id drawn short at its box, a handle as it is, the rest by its box.
        let none = SeatNames::new("here");
        assert_eq!(none.printed(SEAT), "…456789ab@box1");
        assert_eq!(none.printed("cc@artifacts"), "cc@artifacts");
        assert_eq!(none.printed("lab2x1@lab2x1"), "lab2x1@lab2x1");
        assert_eq!(none.printed("operator"), "a seat on here");
        assert_eq!(none.printed("  "), "a seat on here");
    }

    /// A board question is a `PendingCard` for the dock and the push, carrying who asks, and
    /// never streams; a child's card and a peer's are no card at all here, from an event or from
    /// the watch's snapshot.
    #[test]
    fn a_board_question_is_the_docks_and_a_childs_card_is_nobodys_here() {
        for e in [
            decision_event("q-s-1-0001", true),
            decision_event("q-s-2-0001", false),
            decision_event("adj-s-2-0001", false),
        ] {
            assert!(
                card_from_event(&e, "s-1", &SeatNames::new("testbox")).is_none(),
                "somebody else's card became pending: {e:?}"
            );
        }
        let board = card_from_event(
            &decision_event("seat-ask:cc@proj:abc", true),
            "s-1",
            &SeatNames::new("testbox"),
        )
        .expect("a board question is the dock's");
        assert_eq!(
            board.owner,
            CardOwner::Board {
                seat: "cc@artifacts".into(),
                seat_id: "cc@artifacts".into(),
                board_row: "row".into(),
            }
        );
        assert!(!board.owner.streams_into_chat());
        let own = card_from_event(
            &decision_event("q-s-1-0001", false),
            "s-1",
            &SeatNames::new("testbox"),
        )
        .expect("this session's own question");
        assert_eq!(own.owner, CardOwner::Session);
        assert!(own.owner.streams_into_chat());
        // The fence and the fallback say whose it is, the same keys a push carries.
        let block = card_block(&board);
        let v = fenced(&block, CARD_FENCE);
        assert_eq!(v["owner"], "board");
        assert_eq!(v["seat"], "cc@artifacts");
        assert_eq!(v["seat_id"], "cc@artifacts");
        assert_eq!(v["board_row"], "row");
        assert_eq!(v["title"], "Board question from cc@artifacts");
        assert!(
            block.contains("**Board question from `cc@artifacts`**")
                && !block.contains("The session asks a question"),
            "headed by whose it is, not as this session's ask: {block}"
        );
        let own = fenced(&card_block(&own), CARD_FENCE);
        assert_eq!(own["owner"], "session");
        assert!(own.get("seat").is_none());
        // The watch's snapshot half: a card open when it attached.
        assert!(
            card_from_open(
                &open_card("adj-s-2-0001", "permission", 10, false),
                "s-1",
                &SeatNames::new("testbox"),
            )
            .is_none(),
            "a peer's card open at attach was announced"
        );
        let owners: Vec<CardOwner> = [
            open_card("relay-ask:cc@x:abc", "question", 50, true),
            open_card("adj-s-1-0001", "permission", 10, false),
        ]
        .into_iter()
        .filter_map(|d| card_from_open(&d, "s-1", &SeatNames::new("testbox")))
        .map(|c| c.owner)
        .collect();
        assert_eq!(
            owners,
            vec![
                CardOwner::Board {
                    seat: "cc@artifacts".into(),
                    seat_id: "cc@artifacts".into(),
                    board_row: "row".into(),
                },
                CardOwner::Session,
            ]
        );
    }

    /// A question's `DecisionRequested` as a head sees it: `subagent` set is a board's.
    fn decision_event(req_id: &str, subagent: bool) -> SessionEvent {
        use letibot_sessionlog::event::{OnTimeout, SubagentAsk};
        SessionEvent::DecisionRequested {
            req_id: req_id.into(),
            subagent: subagent.then(|| SubagentAsk {
                handle: "cc@artifacts".into(),
                task: "row".into(),
                root: "s-1".into(),
                role: String::new(),
            }),
            kind: "question".into(),
            call_id: None,
            access: String::new(),
            summary: "which database?".into(),
            target: String::new(),
            write_targets: Vec::new(),
            edits: Vec::new(),
            detail: String::new(),
            options: Vec::new(),
            options_note: String::new(),
            choices: vec!["postgres".into(), "sqlite".into()],
            because: String::new(),
            advice: None,
            shadow: None,
            deadline: None,
            on_timeout: OnTimeout::Ask,
        }
    }

    #[test]
    fn allow_always_carries_its_rule_and_is_not_a_tui_only_rung() {
        let c = card("permission");
        let block = describe_card(&c);
        assert!(block.contains("Always allow"), "{block}");
        assert!(
            !block.contains("only answerable from a TUI head"),
            "an own card's allow_always is a normal choice here: {block}"
        );
        assert!(is_allow_always(&c.options[1]));
        assert!(!is_allow_always(&c.options[0]));
        assert_eq!(default_rule(&c.options[1].label).as_deref(), Some("read"));
    }

    #[test]
    fn the_model_query_parameter_is_decoded() {
        assert_eq!(
            query_param("/v1/cards?model=artifacts%20one%40lab2x1", "model").as_deref(),
            Some("artifacts one@lab2x1")
        );
        assert_eq!(
            query_param("/v1/cards?x=1&model=a+b", "model").as_deref(),
            Some("a b")
        );
        assert_eq!(query_param("/v1/cards", "model"), None);
    }

    fn open_card(req_id: &str, kind: &str, asked_ts: u64, subagent: bool) -> OpenDecision {
        use letibot_sessionlog::event::{OnTimeout, SubagentAsk};
        OpenDecision {
            req_id: req_id.into(),
            kind: kind.into(),
            call_id: None,
            subagent: subagent.then(|| SubagentAsk {
                handle: "cc@artifacts".into(),
                task: "row".into(),
                root: "s-1".into(),
                role: String::new(),
            }),
            access: String::new(),
            summary: "which database?".into(),
            target: String::new(),
            write_targets: Vec::new(),
            edits: Vec::new(),
            detail: String::new(),
            options: vec![
                DecisionOption {
                    option_id: "allow_once".into(),
                    label: "Allow this one".into(),
                    kind: OptionKind::AllowOnce,
                },
                DecisionOption {
                    option_id: "allow_always".into(),
                    label: "Always allow `read`".into(),
                    kind: OptionKind::AllowAlways,
                },
                DecisionOption {
                    option_id: "deny".into(),
                    label: "Deny".into(),
                    kind: OptionKind::RejectOnce,
                },
            ],
            options_note: String::new(),
            choices: vec!["postgres".into(), "sqlite".into()],
            because: String::new(),
            advice: None,
            shadow: None,
            deadline: None,
            on_timeout: OnTimeout::Ask,
            asked_ts,
        }
    }

    fn fenced(block: &str, tag: &str) -> serde_json::Value {
        let open = format!("```{tag}");
        let json = block
            .lines()
            .skip_while(|l| l.trim() != open)
            .skip(1)
            .take_while(|l| l.trim() != "```")
            .collect::<Vec<_>>()
            .join("\n");
        serde_json::from_str(&json).expect("the fence body is JSON")
    }

    #[test]
    fn a_card_block_is_a_fenced_json_contract_before_the_markdown() {
        let c = card("question");
        let block = card_block(&c);
        let v = fenced(&block, CARD_FENCE);
        assert_eq!(v["version"], 1);
        assert_eq!(v["kind"], "question");
        assert_eq!(v["title"], "The session asks a question");
        assert_eq!(v["body"], "which database?");
        assert_eq!(v["because"], "the schema depends on it");
        assert_eq!(v["settled"], false);
        assert_eq!(v["reply"], true);
        assert_eq!(v["free_text"], true);
        assert_eq!(v["options"][0]["number"], 1);
        assert_eq!(v["options"][0]["label"], "postgres");
        assert_eq!(v["options"][1]["label"], "sqlite");
        assert_eq!(v["options"][0]["disabled"], false);
        assert!(
            block.find("```letibot-card").unwrap()
                < block.find("**The session asks a question**").unwrap(),
            "the fence comes before the markdown fallback: {block}"
        );
        assert!(
            block.contains("1. postgres") && block.contains("Reply…"),
            "{block}"
        );

        let p = card("permission");
        let block = card_block(&p);
        let v = fenced(&block, CARD_FENCE);
        assert_eq!(v["kind"], "permission");
        assert_eq!(v["title"], "The session needs permission");
        assert_eq!(v["free_text"], false);
        assert_eq!(v["reply"], false);
        assert_eq!(v["options"][1]["option_id"], "allow_always");
        assert_eq!(v["options"][1]["disabled"], false);
        assert_eq!(v["options"][1]["rule"], "read");
        assert_eq!(v["options"][0]["disabled"], false);
        assert!(v["options"][0].get("rule").is_none());
    }

    #[test]
    fn a_tool_block_carries_the_calls_clock_only_when_one_was_taken() {
        let block = |facts: &ToolFacts| {
            fenced(
                &tool_block("c", "bash", "ls", &ToolOutcome::Ok, "", &[], facts),
                TOOL_FENCE,
            )
        };
        let v = block(&ToolFacts::default());
        assert!(
            v.get("started_ms").is_none() && v.get("duration_ms").is_none(),
            "{v}"
        );
        // A stored row: `ran_ms` is the duration, the row's time its end.
        let v = block(&ToolFacts::default().timed(Some(1_250), 10_000));
        assert_eq!(
            (v["started_ms"].clone(), v["duration_ms"].clone()),
            (json!(8_750), json!(1_250))
        );
        // The events' clock is replaced by the row's, which the history replay reads too.
        let live = ToolFacts {
            started_ms: Some(8_700),
            duration_ms: Some(1_300),
            ..ToolFacts::default()
        };
        let v = block(&live.clone().timed(Some(1_250), 10_000));
        assert_eq!(
            (v["started_ms"].clone(), v["duration_ms"].clone()),
            (json!(8_750), json!(1_250))
        );
        // A row with no `ran_ms` keeps what the events measured.
        let v = block(&live.timed(None, 10_000));
        assert_eq!(
            (v["started_ms"].clone(), v["duration_ms"].clone()),
            (json!(8_700), json!(1_300))
        );
        // No clock on the row: no start is made up.
        let v = block(&ToolFacts::default().timed(Some(5), 0));
        assert!(v.get("started_ms").is_none(), "{v}");
        assert_eq!(v["duration_ms"], 5);
    }

    #[test]
    fn a_tool_block_carries_bounded_output_and_keeps_the_blockquote_fallback() {
        let facts = ToolFacts {
            args: r#"{"path":"notes.txt"}"#.into(),
            ..ToolFacts::default()
        };
        let block = tool_block(
            "call_1",
            "read",
            "notes.txt",
            &ToolOutcome::Ok,
            "412 passed\n",
            &[],
            &facts,
        );
        let v = fenced(&block, TOOL_FENCE);
        assert_eq!(v["version"], TOOL_FENCE_VERSION);
        assert_eq!(v["id"], "call_1");
        assert_eq!(v["name"], "read");
        assert_eq!(v["target"], "notes.txt");
        assert_eq!(v["outcome"], "ok");
        assert_eq!(v["summary"], "412 passed");
        assert_eq!(v["output"], "412 passed\n");
        assert_eq!(v["output_bytes"], 11);
        assert_eq!(v["output_truncated"], false);
        assert_eq!(v["args"], json!({ "path": "notes.txt" }));
        assert_eq!(v["args_bytes"], 20);
        assert_eq!(v["args_truncated"], false);
        assert!(v.get("spill").is_none(), "nothing spilled: {v}");
        assert!(
            v.get("edits").is_none(),
            "a call that changed no file carries no edits: {v}"
        );
        assert!(
            block.contains("> read: notes.txt - ok, 412 passed"),
            "{block}"
        );

        let big = "x".repeat(TOOL_OUTPUT_LIMIT + 100);
        let block = tool_block(
            "call_2",
            "bash",
            "cargo test",
            &ToolOutcome::Failed {
                reason: "boom".into(),
            },
            &big,
            &[],
            &ToolFacts::default(),
        );
        let v = fenced(&block, TOOL_FENCE);
        assert_eq!(v["outcome"], "failed");
        let output = v["output"].as_str().expect("bounded output");
        assert!(
            output.ends_with("… truncated"),
            "{}",
            &output[output.len().saturating_sub(40)..]
        );
        assert!(output.len() < TOOL_OUTPUT_LIMIT + 40);
        assert_eq!(v["output_truncated"], true);
        assert_eq!(v["args"], json!({}), "a call with no arguments says so");
        assert_eq!(v["args_bytes"], 0);
    }

    /// The fence is a PREVIEW of a bigger thing. A spilled result names the locator the tool
    /// route reads, and arguments over the bound travel as text - never as half an object.
    #[test]
    fn a_tool_fence_previews_a_spilled_output_and_cut_arguments() {
        let seam = letibot_transcript::seam::Seam {
            bytes: 9_000,
            lines: 200,
            hash: "0123456789abcdef".into(),
            offset: 300,
        };
        let payload = format!("head\n{}\ntail", seam.render());
        let block = tool_block(
            "call_3",
            "bash",
            "cargo test --workspace",
            &ToolOutcome::Ok,
            &payload,
            &[],
            &ToolFacts {
                args: String::new(),
                full_bytes: Some(9_060),
                spill: Some("0123456789abcdef".into()),
                ..ToolFacts::default()
            },
        );
        let v = fenced(&block, TOOL_FENCE);
        assert_eq!(v["spill"], "0123456789abcdef", "{v}");
        assert_eq!(v["output_bytes"], 9_060, "{v}");
        assert_eq!(v["output_truncated"], true, "{v}");

        let long = "y".repeat(TOOL_ARGS_LIMIT + 500);
        let block = tool_block(
            "call_4",
            "write",
            "big.patch",
            &ToolOutcome::Ok,
            "ok",
            &[],
            &ToolFacts {
                args: long.clone(),
                ..ToolFacts::default()
            },
        );
        let v = fenced(&block, TOOL_FENCE);
        assert_eq!(v["args_bytes"], long.len() as u64, "{v}");
        assert_eq!(v["args_truncated"], true, "{v}");
        let args = v["args"]
            .as_str()
            .expect("a cut call is text, not half an object");
        assert!(args.ends_with("… truncated"), "{args}");
        assert!(args.chars().count() <= TOOL_ARGS_LIMIT + 20);
    }

    /// A mounted MCP name is not a phrase, so the contract carries the tool's words as `label`, the
    /// server it came from as `server`, and the id itself unchanged as `name` - the fallback
    /// blockquote still spells it, because that is the string the client matches its own fallback on.
    #[test]
    fn an_mcp_tool_block_words_the_tool_and_keeps_the_id_it_words() {
        let block = tool_block(
            "call_9",
            "mcp__github__create_issue",
            "title: R712",
            &ToolOutcome::Ok,
            "issue 6281 opened\n",
            &[],
            &ToolFacts::default(),
        );
        let v = fenced(&block, TOOL_FENCE);
        assert_eq!(v["name"], "mcp__github__create_issue");
        assert_eq!(v["label"], "Create Issue");
        assert_eq!(v["server"], "github");
        assert!(
            block.contains("> mcp__github__create_issue: title: R712 - ok, issue 6281 opened"),
            "{block}"
        );
        // A name that is already a phrase keeps its own words, and gains no `server`.
        let v = fenced(
            &tool_block(
                "c",
                "read",
                "notes.txt",
                &ToolOutcome::Ok,
                "x",
                &[],
                &ToolFacts::default(),
            ),
            TOOL_FENCE,
        );
        assert_eq!(v["label"], "Read");
        assert!(v.get("server").is_none());
    }

    /// A stub HTTP server that answers `codes` in order and counts the hits.
    fn stub(codes: Vec<u16>) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let codes = Arc::new(std::sync::Mutex::new(codes));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let code = {
                    let mut g = codes.lock().unwrap_or_else(|e| e.into_inner());
                    if g.is_empty() { 200 } else { g.remove(0) }
                };
                let _ = n;
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let body = r#"{"ok":true}"#;
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}/api/letibot/notify"), hits)
    }

    #[test]
    fn a_refused_notification_names_its_label_and_never_the_body() {
        let body = json!({
            "type": "card",
            "label": "phone",
            "decision_id": "seat-ask:lab2x1/cc-1:ab",
            "markdown": "the question",
        });
        let line = notify_failure_line(&body, "HTTP 404: no user");
        assert_eq!(
            line,
            "letibot-mcp head-api: notify card seat-ask:lab2x1/cc-1:ab for label `phone` failed: HTTP 404: no user"
        );
        assert!(!line.contains("the question"), "{line}");
    }

    #[test]
    fn the_notify_flags_go_together_and_need_an_http_url() {
        let base = vec![
            "--listen".to_string(),
            "127.0.0.1:8792".to_string(),
            "--token-file".to_string(),
            "/tmp/tokens".to_string(),
        ];
        let mut url_only = base.clone();
        url_only.extend(["--notify-url".into(), "http://127.0.0.1:3080/n".into()]);
        assert!(
            parse_args(&url_only)
                .unwrap_err()
                .contains("--notify-token-file"),
            "a notify URL needs its secret file"
        );
        let mut token_only = base.clone();
        token_only.extend(["--notify-token-file".into(), "/tmp/n".into()]);
        assert!(
            parse_args(&token_only)
                .unwrap_err()
                .contains("--notify-url"),
            "a notify secret file needs its URL"
        );
        let mut both = base;
        both.extend([
            "--notify-url".into(),
            "http://127.0.0.1:3080/api/letibot/notify".into(),
            "--notify-token-file".into(),
            "/tmp/n".into(),
        ]);
        let o = parse_args(&both).expect("both flags parse");
        assert_eq!(
            o.notify_url.as_deref(),
            Some("http://127.0.0.1:3080/api/letibot/notify")
        );
        assert!(Notifier::new("https://127.0.0.1/n", "x").is_err());
        assert!(Notifier::new("http://127.0.0.1/n", "x").is_err(), "no port");
        assert!(Notifier::new("http://127.0.0.1:1/api/letibot/notify", "x").is_ok());
    }

    #[test]
    fn a_notify_token_file_must_be_0600_and_its_error_never_prints_the_secret() {
        let dir = std::env::temp_dir().join(format!("head-api-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notify.token");
        let secret = "s3cret-notify-value";
        std::fs::write(&path, format!("{secret}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let why = read_notify_token(&path).unwrap_err();
            assert!(why.contains("0600"), "{why}");
            assert!(
                !why.contains(secret),
                "the error names the file, not its secret: {why}"
            );
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(read_notify_token(&path).expect("0600 reads"), secret);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_notifier_retries_a_5xx_with_backoff_and_never_names_the_secret() {
        let (url, hits) = stub(vec![500, 500]);
        let secret = "s3cret-notify-secret";
        let n = Notifier::new(&url, secret)
            .expect("a url")
            .with_backoff(Duration::from_millis(5));
        n.post(&json!({"type": "card"})).expect("third try lands");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let (url, hits) = stub(vec![500; 8]);
        let n = Notifier::new(&url, secret)
            .expect("a url")
            .with_backoff(Duration::from_millis(5));
        let why = n.post(&json!({"type": "card"})).unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), NOTIFY_ATTEMPTS as usize);
        assert!(why.contains("500"), "{why}");
        assert!(
            !why.contains(secret),
            "the refusal never carries the secret: {why}"
        );
    }

    /// A body that named no lane joins a round that has produced nothing and waits behind one that
    /// has; a lane named is the lane taken.
    #[test]
    fn an_unnamed_lane_joins_a_round_with_no_output_yet() {
        use PromptDelivery::{Queue, Steer};
        assert_eq!(lane_for(None, true), Steer);
        assert_eq!(lane_for(None, false), Queue);
        assert_eq!(lane_for(Some(Queue), true), Queue);
        assert_eq!(lane_for(Some(Steer), false), Steer);
    }

    /// The lane field names its lane or refuses by name: absent and null name none, the two
    /// words mean themselves, and anything else is an error rather than a coin toss.
    #[test]
    fn the_delivery_field_names_its_lane_or_refuses_by_name() {
        assert_eq!(delivery_of(&json!({})).unwrap(), None);
        assert_eq!(delivery_of(&json!({ "delivery": null })).unwrap(), None);
        assert_eq!(
            delivery_of(&json!({ "delivery": "steer" })).unwrap(),
            Some(PromptDelivery::Steer)
        );
        assert_eq!(
            delivery_of(&json!({ "delivery": "queue" })).unwrap(),
            Some(PromptDelivery::Queue)
        );
        let why = delivery_of(&json!({ "delivery": "sideways" })).unwrap_err();
        assert!(why.contains("sideways"), "{why}");
        assert!(delivery_of(&json!({ "delivery": true })).is_err());
    }

    /// A queue preview is one line inside 120 characters: newlines and runs of spaces fold, a
    /// short prompt passes whole, and a long one ends in the ellipsis INSIDE the bound.
    #[test]
    fn a_queue_preview_is_one_line_and_never_past_120_chars() {
        assert_eq!(text_preview("fix\n  the   tests\n"), "fix the tests");
        let exactly = "a".repeat(120);
        assert_eq!(text_preview(&exactly), exactly);
        let long = text_preview(&"ü".repeat(200));
        assert_eq!(
            long.chars().count(),
            120,
            "the ellipsis rides inside the bound"
        );
        assert!(long.ends_with('…'));
        // The cut is on characters, not bytes: a multi-byte prompt is not split mid-letter.
        assert!(std::str::from_utf8(long.as_bytes()).is_ok());
    }

    /// The two queue shapes: the read is one segment past the model, the take-back two, and
    /// anything deeper - or shallower, or with no model - is no route.
    #[test]
    fn the_queue_routes_read_their_model_and_row() {
        assert_eq!(
            session_action_path("/v1/sessions/m%40box/queue"),
            Some(("m%40box", "queue"))
        );
        assert_eq!(
            session_queue_id_path("/v1/sessions/x@box/queue/h2-1"),
            Some(("x@box", "h2-1"))
        );
        // The read itself is not a take-back, and an empty row id or model names nothing.
        assert_eq!(session_queue_id_path("/v1/sessions/x@box/queue"), None);
        assert_eq!(session_queue_id_path("/v1/sessions/x@box/queue/"), None);
        assert_eq!(session_queue_id_path("/v1/sessions//queue/h1-1"), None);
        assert_eq!(session_queue_id_path("/v1/sessions/queue/h1-1"), None);
        // A model id with a slash in it is not one model.
        assert_eq!(session_queue_id_path("/v1/sessions/a/b/queue/h1-1"), None);
        assert_eq!(session_action_path("/v1/sessions/a/queue/h1-1"), None);
    }

    /// The delivery fence is one fenced json line naming the lane and the turn it joined -
    /// the same contract shape the card fence keeps, so a parser that reads `version` and
    /// ignores unknown keys is already compatible.
    #[test]
    fn a_steer_block_is_one_fenced_line_naming_the_turn_it_joined() {
        let block = delivery_block("t-9");
        let v = fenced(&block, DELIVERY_FENCE);
        assert_eq!(v["version"], 1);
        assert_eq!(v["delivery"], "steer");
        assert_eq!(v["turn_id"], "t-9");
        assert_eq!(block.lines().count(), 3, "one fenced line: {block}");
    }

    /// A token paired through `/login chat` is stored under a label that already carries the
    /// front's prefix ([`pair::label_for`]). Adding it again spells `librechat:librechat:<account>`,
    /// and a handle is what a peer's line is signed with, so the doubling is the person's words
    /// filed under somebody else's name.
    #[test]
    fn a_tokens_label_is_prefixed_once_and_never_twice() {
        assert_eq!(head_identity("alice"), "librechat:alice");
        assert_eq!(head_identity("librechat:dead"), "librechat:dead");
        assert_eq!(head_identity("  librechat:dead  "), "librechat:dead");
        assert_eq!(head_identity("librechat"), "librechat:librechat");
    }

    /// The stream binds by the words it sent, not by the speaker the daemon recorded. A
    /// chat head an older daemon classifies as a peer is stored under the sender's handle; a
    /// coalesced operator steer is one row with both lines.
    #[test]
    fn a_completion_binds_to_its_prompt_row_whatever_the_speaker() {
        let user = |text: &str, speaker: Speaker| TranscriptItem::User {
            parts: vec![UserPart::Text { text: text.into() }],
            speaker,
        };
        let peer = Speaker::Peer {
            from: "librechat:librechat:dead".into(),
        };
        let signed = Speaker::signed("librechat:librechat:dead", "test");
        assert_eq!(signed, "librechat:librechat:dead: test");
        assert!(prompt_row_matches(&user(&signed, peer.clone()), "test"));
        assert!(prompt_row_matches(&user("test", Speaker::Operator), "test"));
        assert!(prompt_row_matches(&user("test", Speaker::Agent), "test"));
        assert!(prompt_row_matches(
            &user("first\nsecond", Speaker::Operator),
            "second"
        ));
        assert!(!prompt_row_matches(
            &user("another question", Speaker::Operator),
            "test"
        ));
        assert!(!prompt_row_matches(&user("other: test", peer), "test"));
        assert!(!prompt_row_matches(
            &TranscriptItem::Assistant {
                text: "test".into(),
                tool_calls: vec![],
                truncated: false,
            },
            "test"
        ));
    }

    /// A resume that has not finished is a wait, not a failure.
    #[test]
    fn a_resume_still_running_is_not_reported_as_a_failed_wake() {
        let socket = std::path::Path::new("/run/letibot/testbox/daemon.sock");
        assert_eq!(
            wake_bound_passed(true, "s-asleep", socket),
            Ok(Wake::Waking),
            "an answering daemon is still working through the resume"
        );
        let why = wake_bound_passed(false, "s-asleep", socket)
            .expect_err("a daemon that is not there at all is the failure");
        assert!(
            why.contains("s-asleep") && why.contains("daemon.sock"),
            "{why}"
        );
        // The bound is the resume's own: a conversation with hundreds of rows is a minute of
        // replay.
        assert!(
            WAKE_PATIENCE >= Duration::from_secs(120),
            "a long conversation's resume outlives a {WAKE_PATIENCE:?} bound"
        );
    }

    /// Q16: the L3 floor is a named constant, it is a number a client can compare, and today it is
    /// the version itself - nothing that speaks 1 is refused for speaking 1. The startup line
    /// prints both, and `/v1/info` answers the floor.
    #[test]
    fn the_l3_floor_is_named_and_is_the_version_itself_today() {
        assert_eq!(HEAD_API_PROTOCOL, "1");
        assert_eq!(HEAD_API_OLDEST_CLIENT, "1");
        // A floor is compared as a number by a client, so both have to parse as one.
        let floor: u32 = HEAD_API_OLDEST_CLIENT
            .parse()
            .expect("the floor is a number");
        let said: u32 = HEAD_API_PROTOCOL.parse().expect("the version is a number");
        assert!(floor >= 1);
        assert!(
            floor <= said,
            "a floor above the version this server speaks refuses the server from itself"
        );
    }

    /// `routes` holds names, not paths, and nothing step 2 has not built yet.
    #[test]
    fn the_route_names_are_names_and_name_no_endpoint_that_does_not_exist() {
        for name in ROUTE_NAMES {
            assert!(!name.contains('/'), "{name} is a path, not a name");
            assert!(!name.is_empty());
            assert_eq!(
                Some(*name),
                name.trim().into(),
                "{name} has space around it"
            );
            // Step 2's endpoints (`docs/protocol/auth.md`) do not exist, so they are not routes.
            // `operator.revoke` is today's pairing-link revoke and stays.
            assert!(
                !matches!(
                    *name,
                    "authorize" | "token" | "device_authorization" | "revoke" | "introspect"
                ),
                "{name} is a step 2 endpoint"
            );
        }
        let mut sorted = ROUTE_NAMES.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            ROUTE_NAMES.len(),
            "a route name is listed twice"
        );
        assert!(ROUTE_NAMES.contains(&"chat.completions"));
        assert!(ROUTE_NAMES.contains(&"info"));
    }

    /// The fence map is the constants, so it cannot claim a version the wire does not carry: the
    /// `letibot-tool` bump was reverted, and the answer says 1 because the fence says 1.
    #[test]
    fn the_fence_map_answers_what_the_writers_emit() {
        let fences = fence_versions();
        assert_eq!(fences[TOOL_FENCE], json!(TOOL_FENCE_VERSION));
        assert_eq!(fences[CARD_FENCE], json!(CARD_FENCE_VERSION));
        assert_eq!(fences[FILES_FENCE], json!(FILES_FENCE_VERSION));
        assert_eq!(fences[notices::NOTICE_FENCE], json!(NOTICE_FENCE_VERSION));
        assert_eq!(fences[MEDIA_FENCE], json!(MEDIA_FENCE_VERSION));
        assert_eq!(fences[DELIVERY_FENCE], json!(DELIVERY_FENCE_VERSION));
        assert_eq!(
            fences[letibot_wire::fence::UI],
            json!(letibot_wire::fence::UI_VERSION)
        );
        assert_eq!(fences.as_object().expect("an object").len(), 7);
        // The delivery block on the wire is the number the map answers, and every fence this
        // server writes is still version 1.
        assert!(delivery_block("t1").contains(&format!("\"version\":{DELIVERY_FENCE_VERSION}")));
        for (name, v) in fences.as_object().expect("an object") {
            assert_eq!(v, &json!(1), "{name} moved: a fence version is a contract");
        }
    }

    /// The absolute URL the discovery documents and the `401` carry comes from the `Host` the
    /// client asked with, and a `Host` is the client's word about the world: only what an
    /// authority is made of survives.
    #[test]
    fn the_base_url_takes_the_host_and_refuses_what_is_not_an_authority() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).expect("connect");
        let (accepted, _) = listener.accept().expect("accept");
        let req = |host: Option<&str>| crate::browser::http::Request {
            method: "GET".into(),
            path: "/v1/info".into(),
            headers: host
                .map(|h| vec![("host".to_string(), h.to_string())])
                .unwrap_or_default(),
            body: Vec::new(),
        };
        // `base_url` reads the ACCEPTED socket, as the server does: its local address is the
        // listening one, which is what a client has to dial again.
        assert_eq!(
            base_url(&accepted, &req(Some("chat.example:3080"))),
            "http://chat.example:3080"
        );
        assert_eq!(
            base_url(&accepted, &req(Some("  spaced.example  "))),
            "http://spaced.example"
        );
        assert_eq!(
            base_url(&accepted, &req(Some("evil.example/\"x"))),
            "http://evil.examplex",
            "a quote must not reach a quoted-string"
        );
        // No `Host`, and one that is nothing but punctuation: the address of the socket the client
        // is holding, which is the bound the startup line prints.
        assert_eq!(base_url(&accepted, &req(None)), format!("http://{addr}"));
        assert_eq!(
            base_url(&accepted, &req(Some("!!!"))),
            format!("http://{addr}")
        );
        drop(client);
    }
    #[test]
    fn term_is_off_unless_asked_for() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let base = ["--listen", "127.0.0.1:1", "--token-file", "/t"];
        assert!(!parse_args(&args(&base)).unwrap().term);
        let mut on = base.to_vec();
        on.push("--term");
        assert!(parse_args(&args(&on)).unwrap().term);
    }

    /// `GET /v1/term`: off by default, owner only when on, then a websocket with a known target.
    #[test]
    fn the_terminal_door_is_off_then_owner_only_then_a_websocket() {
        let token = |label: &str, token: &str, owner: bool| Token {
            label: label.into(),
            token: token.into(),
            created: None,
            owner,
            scopes: None,
            shares: Vec::new(),
        };
        let dir = std::env::temp_dir().join(format!("term-door-{}", std::process::id()));
        let start = |on: bool| {
            let server = Server::new(
                vec![
                    token("own", "tok-own", true),
                    token("phone", "tok-phone", false),
                ],
                dir.join("store"),
                dir.join("run"),
                "box1".into(),
            )
            .with_term(on);
            let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
            let addr = listener.local_addr().unwrap();
            std::thread::spawn(move || serve(listener, Arc::new(server)));
            addr
        };
        let ask = |addr: SocketAddr, token: &str, path: &str, upgrade: bool| {
            let mut s = TcpStream::connect(addr).unwrap();
            let extra = if upgrade {
                "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
            } else {
                ""
            };
            write!(
                s,
                "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n{extra}\r\n"
            )
            .unwrap();
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut s, &mut text);
            let status: u16 = text[9..12].parse().unwrap();
            let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            (
                status,
                v["error"]["code"].as_str().unwrap_or("").to_string(),
            )
        };
        let off = start(false);
        assert_eq!(
            ask(off, "tok-own", "/v1/term?target=byobu", true),
            (404, "term_off".into())
        );
        let on = start(true);
        assert_eq!(
            ask(on, "tok-phone", "/v1/term?target=byobu", true),
            (403, "not_owner".into())
        );
        assert_eq!(
            ask(on, "tok-own", "/v1/term?target=byobu", false),
            (400, "not_websocket".into())
        );
        assert_eq!(
            ask(on, "tok-own", "/v1/term?target=sh", true),
            (400, "invalid_query".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
