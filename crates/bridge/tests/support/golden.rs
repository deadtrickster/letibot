//! Head-api's real output, pinned as the contract LibreChat's staging mock replays.
//!
//! A test hands what the server really answered to [`assert_golden`]; the file under
//! `tests/fixtures/head_api/` is the same bytes with the volatile parts replaced by placeholders
//! ([`normalise`]). One byte differs and the test fails with both texts, so the mock is taught the
//! diff; `UPDATE_FIXTURES=1` rewrites the files instead. The directory's README has the formats.

use std::path::{Path, PathBuf};

/// Where the goldens live, under the crate.
pub const DIR: &str = "tests/fixtures/head_api";

/// The volatile facts of one run. Every one of them is a value the mock fills in itself, so each
/// becomes a placeholder.
#[derive(Debug, Clone)]
pub struct Volatile {
    /// The session's id: it is inside every own `req_id`, in `session_id` and in the aliases.
    pub session: String,
    /// The session's display title right now (its model id without `@box`): the first prompt's
    /// slug, and a titling change is not part of this contract. Empty: nothing is masked.
    pub title: String,
    /// The workspace path of the session rows and folders: a temp dir per test.
    pub workspace: String,
}

/// The placeholders, as the mock reads them.
pub const SESSION: &str = "<session>";
pub const TITLE: &str = "<title>";
/// `<name>@<box>`: the model id a completion was addressed by, and every alias.
pub const MODEL: &str = "<model>";
pub const MODEL_ID: &str = "<model_id>";
/// A session row's `llm`: a session started on the box default carries that default, which is
/// not the same on every box the suite runs on.
pub const LLM: &str = "<llm>";
/// After the `chatcmpl-` the id keeps.
pub const ID: &str = "<id>";
pub const CREATED: &str = "<created>";
pub const CREATED_MS: &str = "<created_ms>";
pub const LAST_ACTIVITY_MS: &str = "<last_activity_ms>";
/// A value card's deadline: the helper's own give-up time, a now plus a wait.
pub const DEADLINE_MS: &str = "<deadline_ms>";
pub const WORKSPACE: &str = "<workspace>";
/// A card's id keeps its kind's prefix (`q-`, `adj-`, `relay-ask:`, `seat-ask:`) and loses the
/// rest: a question's number is a sequence over the whole daemon, a relay's hash its ask's.
pub const REQ_ID: &str = "<req_id>";
/// The turn an interrupt stopped: the daemon's id for it. In a history page it is the same key
/// naming the transcript row that opened the item's turn.
pub const TURN_ID: &str = "<turn_id>";
/// How long a provider notice has been standing: the transport lag in a stream's delta, the
/// standing time in a status read. Never the same byte twice.
pub const SINCE_MS: &str = "<since_ms>";
/// When a seat's board was last written (`GET /v1/seats`, `GET /v1/seats/{id}/todos`).
pub const UPDATED_MS: &str = "<updated_ms>";
pub const CHANGED_MS: &str = "<changed_ms>";
/// A queued prompt's row id: `h<head>-<n>`, the head's counter over this session's prompts.
pub const QUEUE_ID: &str = "<queue_id>";
/// The moment a prompt joined the queue, a room message was said, or a child's row was written,
/// in milliseconds.
pub const TS: &str = "<ts>";
/// A transcript row's own creation time, in ms: every history item carries one.
pub const TS_MS: &str = "<ts>";
/// A child's own start: the daemon's clock at the moment it was spawned, which no two runs
/// share.
pub const STARTED_MS: &str = "<started_ms>";
/// A seat job's clocks: when it ended and how long it ran - the wall clock of the job's own row.
pub const ENDED_MS: &str = "<ended_ms>";
pub const ELAPSED_MS: &str = "<elapsed_ms>";
/// How long a tool call ran: a measurement, never the same twice.
pub const DURATION_MS: &str = "<duration_ms>";
/// The hex part of a media id, after its `m-`: a hash of the session, so another run holds another
/// string, and a mock that pinned one could never fetch the other.
pub const MEDIA_ID: &str = "<media_id>";

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(DIR)
}

/// `text` as head-api really answered it, with every volatile part replaced by its placeholder.
/// A keepalive comment is dropped: it comes on a timer, not from the contract.
pub fn normalise(text: &str, v: &Volatile) -> String {
    let mut s = text.replace(v.session.as_str(), SESSION);
    if !v.workspace.is_empty() {
        s = s.replace(v.workspace.as_str(), WORKSPACE);
    }
    s = mask_strings_ending_with(&s, "@testbox", MODEL);
    s = map_json_string(&s, "model_id", |_| Some(MODEL_ID.to_string()));
    s = map_json_string(&s, "llm", |_| Some(LLM.to_string()));
    if !v.title.is_empty() {
        let title = v.title.as_str();
        s = map_json_string(&s, "title", |t| (t == title).then(|| TITLE.to_string()));
    }
    for key in ["req_id", "decision_id", "pending_card"] {
        s = map_json_string(&s, key, id_placeholder);
    }
    s = map_json_string(&s, "turn_id", |_| Some(TURN_ID.to_string()));
    // A fence inside a streamed message's text is JSON-escaped, so the delivery fence
    // spells its turn `\"turn_id\":\"…\"`; the same placeholder covers both spellings.
    s = map_escaped_json_string(&s, "turn_id", |_| Some(TURN_ID.to_string()));
    // A queue row answers to `h<head>-<n>`; nothing else in the set does, so the mask cannot
    // touch a `chatcmpl-…` id, a session id or a tool call id. Row ids also appear inside a
    // refusal's sentence, where the word shape carries them instead of a key.
    s = map_json_string(&s, "id", |v| {
        notice_id_placeholder(v).or_else(|| is_row_id(v).then(|| QUEUE_ID.to_string()))
    });
    // And the same notice id inside a message's text, where the fence is JSON-escaped.
    s = map_escaped_json_string(&s, "id", notice_id_placeholder);
    s = map_json_string(&s, "withdrawn", |v| {
        is_row_id(v).then(|| QUEUE_ID.to_string())
    });
    s = map_json_string(&s, "message", mask_row_ids);
    s = mask_runs(&s, "\"ts\":", |c| c.is_ascii_digit(), TS);
    s = mask_runs(&s, "\"last_ts\":", |c| c.is_ascii_digit(), TS);
    s = mask_runs(&s, "\"chatcmpl-", |c| c.is_ascii_hexdigit(), ID);
    s = mask_runs(&s, "\"created\":", |c| c.is_ascii_digit(), CREATED);
    // A row's creation time, compact (the body as sent) and pretty (a fixture a person reads).
    s = mask_runs(&s, "\"ts\":", |c| c.is_ascii_digit(), TS_MS);
    s = mask_runs(&s, "\"ts\": ", |c| c.is_ascii_digit(), TS_MS);
    s = mask_runs(&s, "\"created_ms\":", |c| c.is_ascii_digit(), CREATED_MS);
    s = mask_runs(
        &s,
        "\"last_activity_ms\":",
        |c| c.is_ascii_digit(),
        LAST_ACTIVITY_MS,
    );
    // A value card's deadline, and the same field inside the fence a notify payload
    // carries as an escaped string: a golden may not pin a wall clock in either form.
    s = mask_runs(&s, "\"deadline_ms\":", |c| c.is_ascii_digit(), DEADLINE_MS);
    s = mask_runs(
        &s,
        "\\\"deadline_ms\\\":",
        |c| c.is_ascii_digit(),
        DEADLINE_MS,
    );
    // A notice fence inside a message's text is JSON escaped, so its `since_ms` is spelled `\"…\"`.
    s = mask_runs(&s, "\"updated_ms\":", |c| c.is_ascii_digit(), UPDATED_MS);
    s = mask_runs(&s, "\"changed_ms\":", |c| c.is_ascii_digit(), CHANGED_MS);
    for needle in ["\"since_ms\":", "\\\"since_ms\\\":"] {
        s = mask_runs(&s, needle, |c| c.is_ascii_digit(), SINCE_MS);
    }
    for (needle, placeholder) in [
        ("\"started_ms\":", STARTED_MS),
        ("\"ended_ms\":", ENDED_MS),
        ("\"elapsed_ms\":", ELAPSED_MS),
        // A tool fence's clock, escaped inside a message's text.
        ("\\\"started_ms\\\":", STARTED_MS),
        ("\\\"duration_ms\\\":", DURATION_MS),
        // A row's clock inside a fence a message's text carries as an escaped string.
        ("\\\"ts\\\":", TS),
    ] {
        s = mask_runs(&s, needle, |c| c.is_ascii_digit(), placeholder);
    }
    // A media id, in the fence and in the same fence escaped inside a message's text.
    for needle in ["\"id\":\"m-", "\\\"id\\\":\\\"m-"] {
        s = mask_runs(&s, needle, |c| c.is_ascii_hexdigit(), MEDIA_ID);
    }
    s.replace(": keepalive\n\n", "")
}

/// A notice's own id is `code@ts`: the clock is masked so a golden pins the shape and not the wall.
fn notice_id_placeholder(value: &str) -> Option<String> {
    let (code, ts) = value.split_once('@')?;
    (!code.is_empty() && !ts.is_empty() && ts.chars().all(|c| c.is_ascii_digit()))
        .then(|| format!("{code}@{TS}"))
}

/// The fixture of one HTTP reply: the status line, then the body as sent.
pub fn reply(status: u16, body: &str) -> String {
    format!("HTTP/1.1 {status}\n{body}\n")
}

/// The fixture of one notify push: the POST body, pretty-printed (the mock reads it as JSON).
pub fn pretty(raw: &str) -> String {
    let v: serde_json::Value =
        serde_json::from_str(raw).unwrap_or_else(|e| panic!("a notify body is JSON: {e}: {raw}"));
    let mut s = serde_json::to_string_pretty(&v).expect("serialisable");
    s.push('\n');
    s
}

/// `text` is what head-api really answered, normalised; the golden `name` under [`DIR`] is the
/// contract. A byte differs and this fails with both; `UPDATE_FIXTURES=1` writes the file instead.
pub fn assert_golden(name: &str, text: &str) {
    let path = dir().join(name);
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().expect("a dir")).expect("the fixture dir");
        std::fs::write(&path, text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
    let pinned = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e} (run with UPDATE_FIXTURES=1 to write it)",
            path.display()
        )
    });
    assert!(
        pinned == text,
        "{} is not what head-api answers now. If the change is meant, run with \
         UPDATE_FIXTURES=1 and teach the LibreChat staging mock the diff.\n--- checked in\n{}\n--- now\n{}",
        path.display(),
        pinned,
        text
    );
}

/// `q-…`, `adj-…`, `relay-ask:…`, `seat-ask:…`, `secret-…` keep their prefix; the rest is
/// [`REQ_ID`]. A mode confirmation's id is `<head>:<that head's request>` (`Harness::ask_mode_confirm`)
/// and both halves are one connection's own counting, so the whole id is the placeholder.
fn id_placeholder(value: &str) -> Option<String> {
    if let Some((head, rest)) = value.split_once(':')
        && let Some(digits) = head.strip_prefix('h')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && !rest.is_empty()
    {
        return Some(REQ_ID.to_string());
    }
    ["q-", "adj-", "relay-ask:", "seat-ask:", "secret-"]
        .into_iter()
        .find(|prefix| value.starts_with(prefix))
        .map(|prefix| format!("{prefix}{REQ_ID}"))
}

/// Every JSON string value under `key` becomes what `to` makes of it; `None` keeps it. The key
/// is matched unescaped, so a fence inside a message's text is never taken for the field.
fn map_json_string(text: &str, key: &str, to: impl Fn(&str) -> Option<String>) -> String {
    let needle = format!("\"{key}\":\"");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(&needle) {
        let open = at + needle.len();
        let Some(close) = json_string_end(&rest[open..]) else {
            break;
        };
        let value = &rest[open..open + close];
        out.push_str(&rest[..open]);
        match to(value) {
            Some(new) => out.push_str(&new),
            None => out.push_str(value),
        }
        rest = &rest[open + close..];
    }
    out.push_str(rest);
    out
}

/// Where the string opened at `[0]` (after its quote) ends: the offset of its closing quote,
/// past every `\`-escaped character.
fn json_string_end(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return Some(i);
        }
    }
    None
}

/// Every run of `is` characters right after `prefix` becomes `placeholder`.
fn mask_runs(text: &str, prefix: &str, is: impl Fn(char) -> bool, placeholder: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(prefix) {
        let start = at + prefix.len();
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let run = rest
            .chars()
            .take_while(|c| is(*c))
            .map(char::len_utf8)
            .sum::<usize>();
        if run == 0 {
            // A null or a string under this key: keep looking, since the same key later in the
            // body may still carry the clock.
            continue;
        }
        out.push_str(placeholder);
        rest = &rest[run..];
    }
    out.push_str(rest);
    out
}

/// The shape of a queued prompt's row id: `h<head>-<n>`, the head's counter over the session's
/// prompts. Nothing else head-api answers with takes this shape.
fn is_row_id(v: &str) -> bool {
    let Some((head, n)) = v.split_once('-') else {
        return false;
    };
    let Some(head) = head.strip_prefix('h') else {
        return false;
    };
    !head.is_empty()
        && head.chars().all(|c| c.is_ascii_digit())
        && !n.is_empty()
        && n.chars().all(|c| c.is_ascii_digit())
}

/// Every `h<head>-<n>` word inside a sentence becomes [`QUEUE_ID`]: the named take-back says NO
/// with the row id in its prose, and a golden may not pin a per-run head counter.
fn mask_row_ids(value: &str) -> Option<String> {
    fn digits(s: &str) -> &str {
        let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        &s[..end]
    }
    fn word_end(s: &str) -> bool {
        s.chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-'))
    }
    let mut out = String::with_capacity(value.len());
    let mut replaced = false;
    let mut rest = value;
    while let Some(at) = rest.find('h') {
        // Word-bounded on both sides, so `chatcmpl-…`, `h…` inside a longer word, and model
        // ids pass through untouched.
        let before_ok = at == 0 || {
            let c = rest.as_bytes()[at - 1];
            !(c.is_ascii_alphanumeric() || c == b'-')
        };
        let tail = &rest[at + 1..];
        let head = digits(tail);
        let after = &tail[head.len()..];
        let n = digits(after.strip_prefix('-').unwrap_or(""));
        if before_ok && !head.is_empty() && !n.is_empty() && word_end(&after[n.len() + 1..]) {
            out.push_str(&rest[..at]);
            out.push_str(QUEUE_ID);
            rest = &after[n.len() + 1..];
            replaced = true;
        } else {
            out.push_str(&rest[..=at]);
            rest = &rest[at + 1..];
        }
    }
    out.push_str(rest);
    replaced.then_some(out)
}

/// Like [`map_json_string`], for a key inside a JSON string that itself carries JSON: a fence a
/// completion streams spells its keys `\"key\":\"value\"`.
fn map_escaped_json_string(text: &str, key: &str, to: impl Fn(&str) -> Option<String>) -> String {
    let needle = format!("\\\"{key}\\\":\\\"");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(&needle) {
        let open = at + needle.len();
        let Some(close) = rest[open..].find("\\\"") else {
            break;
        };
        let value = &rest[open..open + close];
        out.push_str(&rest[..open]);
        match to(value) {
            Some(new) => out.push_str(&new),
            None => out.push_str(value),
        }
        rest = &rest[open + close..];
    }
    out.push_str(rest);
    out
}

/// Every JSON string that ends in `suffix` (a model id in a field or in the aliases) becomes
/// `placeholder`.
fn mask_strings_ending_with(text: &str, suffix: &str, placeholder: &str) -> String {
    let close = format!("{suffix}\"");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(end) = rest.find(&close) {
        let Some(open) = rest[..end].rfind('"') else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push('"');
        out.push_str(placeholder);
        out.push('"');
        rest = &rest[end + close.len()..];
    }
    out.push_str(rest);
    out
}
