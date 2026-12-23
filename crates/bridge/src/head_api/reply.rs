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

use std::io::Write;
use std::net::TcpStream;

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
}

/// A JSON answer with nothing added but the stamps.
pub fn json(stream: &mut TcpStream, status: u16, origin: Option<&str>, body: &serde_json::Value) {
    json_with(stream, status, origin, "", body);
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
    let disposition = name.map(|name| {
        let clean: String = name
            .chars()
            .filter(|c| *c != '"' && *c != '\\' && !c.is_control())
            .take(128)
            .collect();
        format!("Content-Disposition: inline; filename=\"{clean}\"\r\n")
    });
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
}
