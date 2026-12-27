//! A blocking HTTP/1.1 client for `POST /completion` and bearer-authenticated node requests.
//! Hand-written because the turn engine needs byte-level control of `text/event-stream` and an async
//! runtime does not belong under a pure state machine. TLS, redirects and HTTP/2 are absent on purpose.

pub mod reset;
pub mod retry;
pub mod zai;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A caller's cancel flag. A request given one polls it on every short read slice, so a
/// server that has sent nothing for minutes can still be abandoned promptly.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// How long a cancellable read waits before looking at the flag again.
const CANCEL_SLICE: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub enum HttpError {
    Io(std::io::Error),
    /// The server answered, but not with 2xx. The body is kept: llama.cpp puts a
    /// JSON error object there and discarding it turns a precise complaint into
    /// "the request failed".
    Status {
        code: u16,
        body: String,
        /// `Retry-After`, in seconds, when the server sent one: the provider's own answer to *when
        /// may I come back*, and the only form of it a machine can act on.
        retry_after: Option<u64>,
    },
    Malformed(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Io(e) => write!(f, "http io: {e}"),
            HttpError::Status { code, body, .. } => write!(f, "http {code}: {body}"),
            HttpError::Malformed(m) => write!(f, "malformed http response: {m}"),
        }
    }
}

impl std::error::Error for HttpError {}

impl From<std::io::Error> for HttpError {
    fn from(e: std::io::Error) -> Self {
        HttpError::Io(e)
    }
}

/// Where the model server is, and how patient to be with it.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    /// How long to wait for the next byte. Not a total-request timeout: a cold model
    /// reload and a long prefill both take minutes and are progress, not a hang, so
    /// this resets on every chunk where a total timeout would kill a healthy turn.
    pub read_timeout: Duration,
    pub connect_timeout: Duration,
    /// A flag the turn's caller may set to abandon a request in flight.
    pub cancel: Option<Cancel>,
}

impl Endpoint {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Endpoint {
            host: host.into(),
            port,
            // Above a cold model reload, the longest gap between bytes this endpoint
            // can legitimately produce.
            read_timeout: Duration::from_secs(180),
            connect_timeout: Duration::from_secs(10),
            cancel: None,
        }
    }

    /// The same endpoint with a cancel flag its reads poll.
    pub fn with_cancel(mut self, cancel: Cancel) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// `HOST:PORT`, as a person types it. The inverse of [`Endpoint::authority`], so
    /// an address written to a file comes back as the same endpoint. `rsplit_once`
    /// because an IPv6 literal contains colons and only the last one separates the port.
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let (host, port) = s
            .rsplit_once(':')
            .ok_or_else(|| format!("`{s}` is not HOST:PORT"))?;
        if host.is_empty() {
            return Err(format!("`{s}` has no host"));
        }
        let port: u16 = port
            .parse()
            .map_err(|e| format!("`{s}`: port {port}: {e}"))?;
        Ok(Endpoint::new(host, port))
    }
}

/// One HTTP response body, delivered as a stream of decoded bytes.
pub struct Body {
    reader: BufReader<TcpStream>,
    framing: Framing,
    done: bool,
    /// The chunk-size line, kept between chunks as bytes and reused via `clear`: a fresh `Vec`
    /// and `String` per chunk was an allocation per chunk for a line of four hex digits.
    size_line: Vec<u8>,
    cancel: Option<Cancel>,
    read_timeout: Duration,
}

enum Framing {
    Chunked,
    Length(usize),
    UntilClose,
}

fn cancelled() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "the request was cancelled by its caller",
    )
}

fn check_cancel(cancel: Option<&Cancel>) -> std::io::Result<()> {
    if cancel.is_some_and(Cancel::is_cancelled) {
        return Err(cancelled());
    }
    Ok(())
}

fn retryable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
    )
}

/// One read, retried across the short slices a cancellable socket uses until the real timeout
/// or the flag says stop. The timeout resets on each chunk, as `Endpoint::read_timeout` promises.
fn read_some(
    reader: &mut BufReader<TcpStream>,
    buf: &mut [u8],
    cancel: Option<&Cancel>,
    timeout: Duration,
) -> std::io::Result<usize> {
    let end = Instant::now() + timeout;
    loop {
        check_cancel(cancel)?;
        match reader.read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if retryable(&e) => {
                check_cancel(cancel)?;
                if Instant::now() >= end {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

fn read_exact_cancellable(
    reader: &mut BufReader<TcpStream>,
    mut buf: &mut [u8],
    cancel: Option<&Cancel>,
    timeout: Duration,
) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = read_some(reader, buf, cancel, timeout)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

/// Read one line into `out`, stopping at `needle` and consuming no byte past it.
fn read_until_cancellable(
    reader: &mut BufReader<TcpStream>,
    needle: u8,
    out: &mut Vec<u8>,
    cancel: Option<&Cancel>,
    timeout: Duration,
) -> std::io::Result<usize> {
    let end = Instant::now() + timeout;
    let mut total = 0;
    loop {
        check_cancel(cancel)?;
        let (consume, done) = match reader.fill_buf() {
            Ok([]) => return Ok(total),
            Ok(b) => match b.iter().position(|&x| x == needle) {
                Some(pos) => {
                    out.extend_from_slice(&b[..=pos]);
                    (pos + 1, true)
                }
                None => {
                    out.extend_from_slice(b);
                    (b.len(), false)
                }
            },
            Err(e) if retryable(&e) => {
                check_cancel(cancel)?;
                if Instant::now() >= end {
                    return Err(e);
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        reader.consume(consume);
        total += consume;
        if done {
            return Ok(total);
        }
    }
}

/// Read exactly `n` bytes into `buf`. The buffer grows as bytes arrive, because `n` is the
/// server's word and a size it cannot back must not be allocated up front. It keeps its capacity
/// across chunks.
fn fill(
    reader: &mut BufReader<TcpStream>,
    buf: &mut Vec<u8>,
    mut n: usize,
    cancel: Option<&Cancel>,
    timeout: Duration,
) -> std::io::Result<()> {
    let mut chunk = [0u8; 8192];
    while n > 0 {
        let want = n.min(chunk.len());
        let got = read_some(reader, &mut chunk[..want], cancel, timeout)?;
        if got == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..got]);
        n -= got;
    }
    Ok(())
}

impl Body {
    /// Read the next chunk of decoded body bytes into `buf`, or `false` at end of
    /// body. The caller brings the buffer because both callers copy the bytes into a
    /// buffer of their own anyway, so a fresh `Vec` per chunk is allocated and freed.
    fn next_bytes(&mut self, buf: &mut Vec<u8>) -> Result<bool, HttpError> {
        buf.clear();
        if self.done {
            return Ok(false);
        }
        let cancel = self.cancel.as_ref();
        let timeout = self.read_timeout;
        match self.framing {
            Framing::Chunked => {
                self.size_line.clear();
                if read_until_cancellable(
                    &mut self.reader,
                    b'\n',
                    &mut self.size_line,
                    cancel,
                    timeout,
                )? == 0
                {
                    self.done = true;
                    return Err(HttpError::Malformed(
                        "connection closed mid-chunk: the server went away before the \
                         terminating 0-length chunk, so the response is incomplete and \
                         must not be treated as a finished turn"
                            .into(),
                    ));
                }
                let size_line = String::from_utf8_lossy(&self.size_line);
                let size =
                    usize::from_str_radix(size_line.trim().split(';').next().unwrap_or(""), 16)
                        .map_err(|_| HttpError::Malformed(format!("chunk size {:?}", size_line)))?;
                if size == 0 {
                    self.done = true;
                    return Ok(false);
                }
                fill(&mut self.reader, buf, size, cancel, timeout)?;
                let mut crlf = [0u8; 2];
                read_exact_cancellable(&mut self.reader, &mut crlf, cancel, timeout)?;
                Ok(true)
            }
            Framing::Length(n) => {
                fill(&mut self.reader, buf, n, cancel, timeout)?;
                self.done = true;
                Ok(true)
            }
            Framing::UntilClose => {
                let mut chunk = [0u8; 8192];
                loop {
                    let n = read_some(&mut self.reader, &mut chunk, cancel, timeout)?;
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                self.done = true;
                Ok(true)
            }
        }
    }

    /// Consume the whole body as text.
    pub fn read_to_string(mut self) -> Result<String, HttpError> {
        let mut out = Vec::new();
        let mut chunk = Vec::new();
        while self.next_bytes(&mut chunk)? {
            out.extend_from_slice(&chunk);
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Consume the whole body into a writer, byte for byte, and say how many bytes arrived.
    /// A download is not text: `read_to_string` replaces every non-UTF-8 sequence on the way,
    /// so a checkpoint read through it would hash to something nobody pinned.
    pub fn read_to_writer<W: Write>(mut self, out: &mut W) -> Result<u64, HttpError> {
        let mut total = 0u64;
        let mut chunk = Vec::new();
        while self.next_bytes(&mut chunk)? {
            out.write_all(&chunk)?;
            total += chunk.len() as u64;
        }
        out.flush()?;
        Ok(total)
    }

    /// Call `on_event` once per `data:` payload of a `text/event-stream`. Returning
    /// `Flow::Stop` closes the connection at once, which is the only abort the
    /// fallback path has: llama.cpp notices the dropped socket and frees the slot.
    pub fn for_each_event<F>(self, mut on_event: F) -> Result<(), HttpError>
    where
        F: FnMut(&str) -> Result<Flow, HttpError>,
    {
        self.for_each_frame(|frame| {
            let mut flow = Flow::Continue;
            for data in &frame.data {
                if on_event(data)? == Flow::Stop {
                    flow = Flow::Stop;
                    break;
                }
            }
            Ok(flow)
        })
    }

    /// Call `on_frame` once per SSE frame, with its `event:`, `id:` and every
    /// `data:` line. The flowy stream resumes from `id:` (`Last-Event-ID`), which
    /// [`Body::for_each_event`] drops, so the connector reads through this.
    pub fn for_each_frame<F>(mut self, mut on_frame: F) -> Result<(), HttpError>
    where
        F: FnMut(SseFrame) -> Result<Flow, HttpError>,
    {
        let mut pending = Vec::<u8>::new();
        let mut chunk = Vec::new();
        while self.next_bytes(&mut chunk)? {
            pending.extend_from_slice(&chunk);
            // SSE frames are terminated by a blank line. A chunk boundary is not a
            // frame boundary - assuming it is works right up until a long tool-call
            // argument spans two TCP segments.
            while let Some(pos) = find(&pending, b"\n\n") {
                // Parsed from a slice of `pending`, not from a copy: a frame is a
                // token, and a `Vec` per frame was allocated and freed for nothing. The
                // `data:` line's `String` stays owned because a frame outlives the borrow.
                let mut frame = SseFrame::default();
                let raw = String::from_utf8_lossy(&pending[..pos]);
                for line in raw.lines() {
                    if let Some(v) = line.strip_prefix("data:") {
                        frame.data.push(v.trim_start().to_string());
                    } else if let Some(v) = line.strip_prefix("event:") {
                        frame.event = Some(v.trim().to_string());
                    } else if let Some(v) = line.strip_prefix("id:") {
                        frame.id = Some(v.trim().to_string());
                    }
                    // A `:` comment line - the heartbeat - is a frame with nothing
                    // in it, and it is still handed over: a reader that wants to
                    // know the connection is alive reads the empty frame.
                }
                // The borrow of `pending` ends with `raw` and the frame's own strings, so the
                // drain is free to take it mutably - and it must come after the parse, which is
                // the whole point of borrowing rather than copying.
                drop(raw);
                pending.drain(..pos + 2);
                if on_frame(frame)? == Flow::Stop {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// One `text/event-stream` frame. Empty `data` with no `event`/`id` is a
/// heartbeat (a `:` comment line).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub id: Option<String>,
    pub data: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Stop,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// One request, as the caller spells it. Headers are appended after `Host` and
/// `Connection: close`, so a caller can add `Authorization`, `Accept` or
/// `Last-Event-ID` without this crate knowing what they mean.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    /// Sent with `Content-Length` when present. `None` sends no body and no
    /// length - a `GET` or a `DELETE`.
    pub body: Option<&'a str>,
}

impl<'a> Request<'a> {
    pub fn get(path: &'a str) -> Self {
        Request {
            method: "GET",
            path,
            headers: &[],
            body: None,
        }
    }

    pub fn delete(path: &'a str) -> Self {
        Request {
            method: "DELETE",
            path,
            headers: &[],
            body: None,
        }
    }

    pub fn post_json(path: &'a str, body: &'a str) -> Self {
        Request {
            method: "POST",
            path,
            headers: &[("Content-Type", "application/json")],
            body: Some(body),
        }
    }

    pub fn with_headers(mut self, headers: &'a [(&'a str, &'a str)]) -> Self {
        self.headers = headers;
        self
    }
}

/// Send one request and hand back the undecoded response body. Non-2xx is
/// [`HttpError::Status`] with the body kept.
pub fn send(endpoint: &Endpoint, req: Request<'_>) -> Result<Body, HttpError> {
    let mut stream = connect(endpoint)?;
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        req.method,
        req.path,
        endpoint.authority()
    );
    // `Accept` is a default the caller may override by naming it. A body that does not stream
    // must not ask for SSE: llama-server answers it with a "stream expected" error event.
    if !req
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("accept"))
    {
        head.push_str(match req.body {
            Some(b) if !asks_for_stream(b) => "Accept: application/json\r\n",
            _ => "Accept: application/json, text/event-stream\r\n",
        });
    }
    for (k, v) in req.headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    if let Some(body) = req.body {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if let Some(body) = req.body {
        stream.write_all(body.as_bytes())?;
    }
    stream.flush()?;
    read_response(BufReader::new(stream), endpoint)
}

/// Whether a JSON body sets `"stream": true`. Quotes inside string values are escaped, so an
/// unescaped `"stream"` key is the body's own field.
pub fn asks_for_stream(body: &str) -> bool {
    body.contains("\"stream\":true") || body.contains("\"stream\": true")
}

/// `POST` a JSON body and hand back the undecoded response body.
pub fn post_json(endpoint: &Endpoint, path: &str, body: &str) -> Result<Body, HttpError> {
    post_json_with(endpoint, path, body, &[])
}

/// The same request with the caller's own headers, which is how a session names itself to a
/// router: `X-Session-Id` beside the body's own key, for a door whose fleet is balanced across
/// instances of the same weights. The two below are defaults a caller may override by naming them.
pub fn post_json_with(
    endpoint: &Endpoint,
    path: &str,
    body: &str,
    headers: &[(&str, &str)],
) -> Result<Body, HttpError> {
    let accept = if asks_for_stream(body) {
        "text/event-stream"
    } else {
        "application/json"
    };
    let mut all: Vec<(&str, &str)> = vec![("Content-Type", "application/json"), ("Accept", accept)];
    for (k, v) in headers {
        if !all.iter().any(|(have, _)| have.eq_ignore_ascii_case(k)) {
            all.push((k, v));
        }
    }
    send(
        endpoint,
        Request {
            method: "POST",
            path,
            headers: &all,
            body: Some(body),
        },
    )
}

/// A plain GET, for the endpoints that describe the server rather than drive it.
/// Same connection discipline and response reader as [`post_json`], because a
/// second hand-rolled HTTP client is a second place for a framing bug to live.
pub fn get(endpoint: &Endpoint, path: &str) -> Result<Body, HttpError> {
    send(
        endpoint,
        Request::get(path).with_headers(&[("Accept", "application/json")]),
    )
}

/// This box's clock, Unix millis - what an HTTP-date in a header is measured against.
fn now_ms_utc() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn connect(endpoint: &Endpoint) -> Result<TcpStream, HttpError> {
    check_cancel(endpoint.cancel.as_ref())?;
    let addr = endpoint
        .authority()
        .parse()
        .map(|a| TcpStream::connect_timeout(&a, endpoint.connect_timeout))
        .unwrap_or_else(|_| TcpStream::connect(endpoint.authority()))?;
    addr.set_nodelay(true)?;
    let slice = if endpoint.cancel.is_some() {
        endpoint.read_timeout.min(CANCEL_SLICE)
    } else {
        endpoint.read_timeout
    };
    addr.set_read_timeout(Some(slice))?;
    Ok(addr)
}

fn read_response(reader: BufReader<TcpStream>, endpoint: &Endpoint) -> Result<Body, HttpError> {
    let (mut reader, cancel, timeout) = (reader, endpoint.cancel.clone(), endpoint.read_timeout);
    let cancel_ref = cancel.as_ref();
    let mut raw = Vec::new();
    if read_until_cancellable(&mut reader, b'\n', &mut raw, cancel_ref, timeout)? == 0 {
        return Err(HttpError::Malformed("empty response".into()));
    }
    let code: u16 = {
        let status_line = String::from_utf8_lossy(&raw);
        status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| HttpError::Malformed(format!("status line {status_line:?}")))?
    };

    let mut chunked = false;
    let mut length: Option<usize> = None;
    // The provider's own answer to *when may I come back*: seconds, in either form RFC 9110 allows -
    // a delay, or a date this box subtracts its own clock from. The prose in a body is
    // `reset::from_prose`'s, read where the failure is handled.
    let mut retry_after: Option<u64> = None;
    loop {
        raw.clear();
        if read_until_cancellable(&mut reader, b'\n', &mut raw, cancel_ref, timeout)? == 0 {
            return Err(HttpError::Malformed("headers truncated".into()));
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        if name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked") {
            chunked = true;
        } else if name == "retry-after" {
            retry_after = reset::from_retry_after(value, now_ms_utc());
        } else if name == "content-length" {
            length = value.parse().ok();
        }
    }

    let framing = if chunked {
        Framing::Chunked
    } else if let Some(n) = length {
        Framing::Length(n)
    } else {
        Framing::UntilClose
    };
    let body = Body {
        reader,
        framing,
        done: false,
        size_line: Vec::new(),
        cancel,
        read_timeout: timeout,
    };

    if !(200..300).contains(&code) {
        return Err(HttpError::Status {
            code,
            body: body.read_to_string()?,
            retry_after,
        });
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_locates_a_frame_boundary_that_straddles_nothing() {
        assert_eq!(find(b"abc\n\ndef", b"\n\n"), Some(3));
        assert_eq!(find(b"abc\ndef", b"\n\n"), None);
    }

    /// A body read into a writer keeps every byte, the ones that are not UTF-8 included: a
    /// checkpoint read as text would hash to something nobody pinned.
    #[test]
    fn a_body_reads_into_a_writer_byte_for_byte() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let body: [u8; 4] = [0x00, 0xff, 0x80, b'x'];
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        });
        let endpoint = Endpoint::new("127.0.0.1", port);
        let mut out: Vec<u8> = Vec::new();
        let body = send(&endpoint, Request::get("/checkpoint")).expect("send");
        let read = body.read_to_writer(&mut out).expect("read");
        assert_eq!(read, 4);
        assert_eq!(out, vec![0x00, 0xff, 0x80, b'x']);
    }

    /// The `Accept` header asks for SSE only on a body that streams: llama-server answers a
    /// non-stream request that asks for it with an error event.
    #[test]
    fn only_a_streaming_body_asks_for_an_event_stream() {
        let seen = |body: &'static str, via_send: bool| -> String {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let got = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut accept = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if line.to_ascii_lowercase().starts_with("accept:") {
                        accept = line[7..].trim().to_string();
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
                accept
            });
            let endpoint = Endpoint::new("127.0.0.1", port);
            let _ = if via_send {
                send(&endpoint, Request::post_json("/v1/chat/completions", body))
            } else {
                post_json(&endpoint, "/v1/chat/completions", body)
            };
            got.join().expect("the server thread")
        };
        let streaming = r#"{"model":"m","stream":true,"messages":[]}"#;
        let plain = r#"{"model":"m","messages":[{"role":"user","content":"say \"stream\":true"}]}"#;
        assert_eq!(seen(streaming, false), "text/event-stream");
        assert_eq!(seen(plain, false), "application/json");
        assert!(seen(streaming, true).contains("text/event-stream"));
        assert_eq!(seen(plain, true), "application/json");
    }

    /// A held stream is abandoned promptly when the caller's flag is set, rather than waiting
    /// out the endpoint's read timeout.
    #[test]
    fn a_cancelled_body_read_stops_promptly() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_in = stop.clone();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                  Connection: close\r\n\r\n",
            );
            let _ = stream.flush();
            while !stop_in.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let cancel = Cancel::new();
        let endpoint = Endpoint::new("127.0.0.1", port).with_cancel(cancel.clone());
        let body = send(&endpoint, Request::get("/stream")).expect("headers arrive");
        let after = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            after.cancel();
        });
        let started = std::time::Instant::now();
        let err = body
            .read_to_string()
            .expect_err("the held body is cancelled");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "waited too long"
        );
        assert!(
            matches!(&err, HttpError::Io(e) if e.kind() == std::io::ErrorKind::Interrupted),
            "the error says cancelled: {err}"
        );
        stop.store(true, Ordering::SeqCst);
    }
}
