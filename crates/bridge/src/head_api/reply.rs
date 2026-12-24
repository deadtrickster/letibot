//! The head-api response writer: the one place this surface formats an answer, so the two
//! protocol headers (`docs/protocol/versioning.md` PROPOSED 2) are on every response this server
//! gives - the `401` included - and on nothing else. `crate::browser::http` is shared with the
//! browser, the guide and the docs server; an `X-Letibot-Protocol` from those would claim a
//! protocol they do not speak, so the shared writer keeps its silence and this module says the
//! lines.
//!
//! What it writes is `browser::http`'s head with the stamps inserted and nothing else moved - the
//! shape of every function below is the shared writer's, so a call site changes by one path and
//! not by an argument. `the_json_head_is_browser_http_plus_the_stamps`,
//! `the_file_head_is_browser_http_plus_the_stamps` and `the_sse_head_is_the_old_head_plus_the_stamps`
//! answer to that, against the shared writer itself.

use std::cell::RefCell;
use std::io::Write;
use std::net::TcpStream;

thread_local! {
    /// The request this thread is answering: `handle` sets it before dispatch, and the reply
    /// wrapper is the one place every answer passes through, so the failed-request log names the
    /// method and path without every route carrying them.
    static REQUEST: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// R734: the scope one request's answers are logged under. `handle` holds it for the thread that
/// reads the request; dropping it clears what the next answer on this thread would have named.
pub struct RequestScope;

impl RequestScope {
    /// Start logging this thread's answers. The method and path are set once the request is read;
    /// an answer before that logs them as `-`.
    pub fn enter() -> RequestScope {
        REQUEST.with(|r| *r.borrow_mut() = Some((String::new(), String::new())));
        RequestScope
    }

    pub fn set(&self, method: &str, path: &str) {
        REQUEST.with(|r| *r.borrow_mut() = Some((method.to_string(), path.to_string())));
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        REQUEST.with(|r| *r.borrow_mut() = None);
    }
}

/// The one line a non-2xx answer logs, or `None` for a 2xx. Only `error.code` (else `error.type`)
/// and `error.message` are read out of the body; the body itself is never written, so no token or
/// whole request can reach the log through it.
pub fn failure_line(
    method: &str,
    path: &str,
    status: u16,
    body: &serde_json::Value,
) -> Option<String> {
    if (200..300).contains(&status) {
        return None;
    }
    let (code, reason) = error_words(body);
    let method = if method.trim().is_empty() {
        "-"
    } else {
        method
    };
    let path = if path.trim().is_empty() { "-" } else { path };
    Some(format!("{method} {path} {status} {code}: {reason}"))
}

/// The `code` and `reason` a failed answer carries, both one line and bounded. A body that is not
/// this server's error shape contributes nothing.
fn error_words(body: &serde_json::Value) -> (String, String) {
    let Some(error) = body.get("error") else {
        return ("-".into(), "-".into());
    };
    match error {
        serde_json::Value::String(s) => (clean(s, 80), clean(s, 200)),
        serde_json::Value::Object(o) => {
            let code = o
                .get("code")
                .and_then(serde_json::Value::as_str)
                .or_else(|| o.get("type").and_then(serde_json::Value::as_str))
                .unwrap_or("-");
            let reason = o
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-");
            (clean(code, 80), clean(reason, 200))
        }
        _ => ("-".into(), "-".into()),
    }
}

fn clean(s: &str, max: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        return one;
    }
    let mut cut: String = one.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Log one line to stderr for a non-2xx answer, when this thread is inside a request.
fn log_failure(status: u16, body: &serde_json::Value) {
    if let Some(line) = logged_failure(status, body) {
        eprintln!("head-api: {line}");
    }
}

/// The line a non-2xx answer would log, under the request scope this thread is in.
fn logged_failure(status: u16, body: &serde_json::Value) -> Option<String> {
    if (200..300).contains(&status) {
        return None;
    }
    REQUEST.with(|r| {
        let borrow = r.borrow();
        let (method, path) = borrow.as_ref()?;
        failure_line(method, path, status, body)
    })
}

/// The two stamp lines, as the head wants them: `\r\n` after each, in the order a log reads them:
/// which protocol, which build.
fn stamps() -> String {
    format!(
        "X-Letibot-Protocol: {}\r\nX-Letibot-Build: {}\r\n",
        super::HEAD_API_PROTOCOL,
        crate::exe_stamp::mine(),
    )
}

/// A JSON answer. `extra` is any header line the caller owes besides the stamps - a `401`'s
/// `WWW-Authenticate` - `\r\n`-terminated, or empty.
pub fn json_with(
    stream: &mut TcpStream,
    status: u16,
    origin: Option<&str>,
    extra: &str,
    body: &serde_json::Value,
) {
    let text = body.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}{}{}Cache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
        crate::browser::http::reason(status),
        text.len(),
        stamps(),
        crate::browser::http::cors(origin),
        extra,
    );
    let _ = stream.flush();
    log_failure(status, body);
}

/// A JSON answer with nothing added but the stamps.
pub fn json(stream: &mut TcpStream, status: u16, origin: Option<&str>, body: &serde_json::Value) {
    json_with(stream, status, origin, "", body);
}

/// The `Content-Disposition` line for a name a row or an upload gave, quotes and controls dropped.
pub fn disposition(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| *c != '"' && *c != '\\' && !c.is_control())
        .take(128)
        .collect();
    format!("Content-Disposition: inline; filename=\"{clean}\"\r\n")
}

/// A response head with the stamps, for a body the caller streams after it. `lines` are the
/// caller's header lines, each `\r\n`-terminated.
pub fn head(stream: &mut TcpStream, status: u16, lines: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} {}\r\n{}{}{lines}Connection: close\r\n\r\n",
        crate::browser::http::reason(status),
        stamps(),
        crate::browser::http::cors(None),
    )
}

/// One whole file, with the type its row gave it and the same `inline` disposition
/// `browser::http::file` gives it. The bytes go out as they are: a PNG is not UTF-8.
pub fn file(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    name: Option<&str>,
    body: &[u8],
) {
    let disposition = name.map(disposition);
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{}{}{}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        crate::browser::http::reason(status),
        body.len(),
        stamps(),
        crate::browser::http::cors(None),
        disposition.unwrap_or_default(),
    );
    let _ = stream.write_all(body);
    let _ = stream.flush();
    log_failure(status, &serde_json::Value::Null);
}

/// An SSE stream's head, with the stamps: a stream is a response, and whoever opened it should be
/// able to say afterwards what it talked to. The events go on as `browser::http::event`, which
/// writes no head of its own.
pub fn sse_head(stream: &mut TcpStream) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        stamps(),
    )?;
    stream.flush()
}

/// The `WWW-Authenticate` of a `401` (RFC 6750 §3 with RFC 9728 §5.2): where the
/// protected-resource metadata is. No `scope` parameter - this server enforces no scope today, so
/// it has none to name (`docs/protocol/auth.md` Discovery; step 2 introduces scopes).
pub fn challenge(base: &str) -> String {
    format!(
        "WWW-Authenticate: Bearer resource_metadata=\"{base}{}\"\r\n",
        super::PATH_WK_PR,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    /// One round trip on loopback: the exact bytes `write` put on the wire, as the client read them.
    /// Bytes and not text, because a file answer carries whatever the file is made of.
    ///
    /// The server side is hung up before reading: the writer sends `Connection: close` but does not
    /// close anything itself, so a live stream here would be an `EOF` that never arrives.
    fn answered(write: impl FnOnce(&mut TcpStream)) -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).expect("connect");
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .expect("a read timeout");
        let (mut server, _) = listener.accept().expect("accept");
        write(&mut server);
        drop(server);
        drop(listener);
        let mut raw = Vec::new();
        client.read_to_end(&mut raw).expect("read the answer");
        raw
    }

    /// The same bytes as words, for the assertions whose answer is text by construction.
    fn said(raw: &[u8]) -> String {
        String::from_utf8_lossy(raw).into_owned()
    }

    /// `shared` with [`stamps`] inserted after its `Content-Length` line: the one difference this
    /// writer is allowed, spelled out rather than assumed.
    fn with_stamps(shared: &[u8]) -> Vec<u8> {
        const LEN: &[u8] = b"Content-Length: ";
        let at = shared
            .windows(LEN.len())
            .position(|w| w == LEN)
            .expect("a Content-Length");
        let end = at
            + LEN.len()
            + shared[at + LEN.len()..]
                .windows(2)
                .position(|w| w == b"\r\n")
                .expect("the line's end")
            + 2;
        let mut want = shared[..end].to_vec();
        want.extend_from_slice(stamps().as_bytes());
        want.extend_from_slice(&shared[end..]);
        want
    }

    /// The head `browser::http::json` writes is kept byte for byte, on every status this server
    /// answers with, and the stamps are the only addition.
    #[test]
    fn the_json_head_is_browser_http_plus_the_stamps() {
        let body = serde_json::json!({"error": {"message": "x", "type": "invalid_request_error"}});
        for status in [
            200u16, 201, 202, 400, 401, 403, 404, 405, 409, 413, 429, 500, 502,
        ] {
            let shared = answered(|s| crate::browser::http::json(s, status, None, &body));
            let mine = answered(|s| json(s, status, None, &body));
            assert_eq!(mine, with_stamps(&shared), "status {status}");
            assert_eq!(
                mine,
                answered(|s| json_with(s, status, None, "", &body)),
                "status {status} with no extra head"
            );
        }
    }

    /// A file's head too, including the name sanitising: the media route is the one answer here
    /// that is not JSON, and it must gain the stamps and lose nothing else.
    #[test]
    fn the_file_head_is_browser_http_plus_the_stamps() {
        for name in [
            Some("picture.png"),
            Some("a\"b\\c.png"),
            Some("control\u{1}\u{7}char.png"),
            None,
        ] {
            let body = b"\x89PNG\r\n\x1a\n not really a png";
            let shared = answered(|s| crate::browser::http::file(s, 200, "image/png", name, body));
            let mine = answered(|s| file(s, 200, "image/png", name, body));
            assert_eq!(mine, with_stamps(&shared), "name {name:?}");
        }
    }

    /// The stream head, byte for byte what head-api wrote by hand before this module existed, with
    /// the stamps inserted after the content type. The literal below IS the old bytes.
    #[test]
    fn the_sse_head_is_the_old_head_plus_the_stamps() {
        let raw = answered(|s| {
            let _ = sse_head(s);
        });
        assert_eq!(
            said(&raw),
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
                stamps()
            )
        );
    }

    /// The point of the module being here and not in `browser::http`: the shared writer says
    /// nothing about a protocol the browser, the guide and the docs server do not speak.
    #[test]
    fn the_shared_writer_still_says_nothing_about_the_protocol() {
        let shared = said(&answered(|s| {
            crate::browser::http::json(s, 200, None, &serde_json::json!({}))
        }));
        assert!(!shared.contains("X-Letibot"), "{shared}");
        assert!(!shared.contains("WWW-Authenticate"), "{shared}");
    }

    #[test]
    fn the_challenge_names_the_metadata_and_no_scope() {
        let said = challenge("http://box:8123");
        assert_eq!(
            said,
            "WWW-Authenticate: Bearer resource_metadata=\
             \"http://box:8123/.well-known/oauth-protected-resource\"\r\n"
        );
        // No `scope=`: this server enforces no scope, so it has none to name (step 2 introduces them).
        assert!(!said.contains("scope="), "{said}");
    }

    /// R734: one line per non-2xx answer, with the method, the path (the model id included), the
    /// status, the code and the reason - and never a body field that is not those two.
    #[test]
    fn a_failed_answer_logs_one_line_and_never_a_body_or_a_token() {
        let path = "/v1/sessions/alice@lab1x1/status";
        assert!(failure_line("GET", path, 200, &serde_json::json!({})).is_none());
        let api = serde_json::json!({
            "error": {"code": "no_session", "message": "no exposed session `alice@lab1x1`"},
            "token": "tok-secret-not-for-the-log",
            "body": "a whole request body"
        });
        let line = failure_line("GET", path, 404, &api).expect("a 404 logs");
        assert_eq!(
            line,
            "GET /v1/sessions/alice@lab1x1/status 404 no_session: no exposed session `alice@lab1x1`"
        );
        assert!(!line.contains('\n'), "one line: {line}");
        assert!(!line.contains("tok-secret"), "never a token: {line}");
        assert!(!line.contains("whole request body"), "never a body: {line}");

        let openai = serde_json::json!({
            "error": {"type": "invalid_request_error", "message": "no bearer token: send `Authorization: Bearer <token>`"}
        });
        let line = failure_line("GET", "/v1/models", 401, &openai).expect("a 401 logs");
        assert_eq!(
            line,
            "GET /v1/models 401 invalid_request_error: no bearer token: send `Authorization: Bearer <token>`"
        );
        let card = serde_json::json!({"error": "pattern_not_allowed"});
        assert_eq!(
            failure_line("POST", "/v1/cards/answer", 400, &card).unwrap(),
            "POST /v1/cards/answer 400 pattern_not_allowed: pattern_not_allowed"
        );
        let odd = serde_json::json!({"ok": false, "text": "not an error shape"});
        assert_eq!(
            failure_line("GET", "/v1/x", 500, &odd).unwrap(),
            "GET /v1/x 500 -: -"
        );
    }

    /// The wrapper logs only inside a request scope, under the method and path `handle` set, and
    /// a 2xx logs nothing at all.
    #[test]
    fn the_reply_wrapper_logs_under_the_request_scope() {
        let body = serde_json::json!({"error": {"code": "no_session", "message": "gone"}});
        assert!(
            logged_failure(404, &body).is_none(),
            "no request scope, no line"
        );
        let scope = RequestScope::enter();
        assert_eq!(
            logged_failure(404, &body).unwrap(),
            "- - 404 no_session: gone"
        );
        scope.set("GET", "/v1/sessions/alice@lab1x1/status");
        assert_eq!(
            logged_failure(404, &body).unwrap(),
            "GET /v1/sessions/alice@lab1x1/status 404 no_session: gone"
        );
        assert!(logged_failure(200, &body).is_none(), "a 2xx logs nothing");
        drop(scope);
        assert!(
            logged_failure(404, &body).is_none(),
            "the scope ends with the request"
        );
    }
}
