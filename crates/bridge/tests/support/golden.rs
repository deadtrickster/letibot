//! R693: head-api's real output, pinned as the contract LibreChat's staging mock replays.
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
/// A value card's deadline: the helper's own give-up time, a now plus a wait (R706).
pub const DEADLINE_MS: &str = "<deadline_ms>";
pub const WORKSPACE: &str = "<workspace>";
/// A card's id keeps its kind's prefix (`q-`, `adj-`, `relay-ask:`, `seat-ask:`) and loses the
/// rest: a question's number is a sequence over the whole daemon, a relay's hash its ask's.
pub const REQ_ID: &str = "<req_id>";
/// The turn an interrupt stopped: the daemon's id for it.
pub const TURN_ID: &str = "<turn_id>";
/// How long a provider notice has been standing: the transport lag in a stream's delta, the
/// standing time in a status read. Never the same byte twice.
pub const SINCE_MS: &str = "<since_ms>";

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
    for key in ["req_id", "decision_id"] {
        s = map_json_string(&s, key, id_placeholder);
    }
    s = map_json_string(&s, "turn_id", |_| Some(TURN_ID.to_string()));
    s = mask_runs(&s, "\"chatcmpl-", |c| c.is_ascii_hexdigit(), ID);
    s = mask_runs(&s, "\"created\":", |c| c.is_ascii_digit(), CREATED);
    s = mask_runs(&s, "\"created_ms\":", |c| c.is_ascii_digit(), CREATED_MS);
    s = mask_runs(
        &s,
        "\"last_activity_ms\":",
        |c| c.is_ascii_digit(),
        LAST_ACTIVITY_MS,
    );
    // A value card's deadline (R706), and the same field inside the fence a notify payload
    // carries as an escaped string: a golden may not pin a wall clock in either form.
    s = mask_runs(&s, "\"deadline_ms\":", |c| c.is_ascii_digit(), DEADLINE_MS);
    s = mask_runs(
        &s,
        "\\\"deadline_ms\\\":",
        |c| c.is_ascii_digit(),
        DEADLINE_MS,
    );
    // A notice fence inside a message's text is JSON escaped, so its `since_ms` is spelled `\"…\"`.
    for needle in ["\"since_ms\":", "\\\"since_ms\\\":"] {
        s = mask_runs(&s, needle, |c| c.is_ascii_digit(), SINCE_MS);
    }
    s.replace(": keepalive\n\n", "")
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
/// [`REQ_ID`].
fn id_placeholder(value: &str) -> Option<String> {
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
            break;
        }
        out.push_str(placeholder);
        rest = &rest[run..];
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
