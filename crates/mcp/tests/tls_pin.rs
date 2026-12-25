//! One server's own trust root. An in-process HTTPS server holds a certificate signed by a test
//! CA: the system roots refuse it, `ca_file` names that CA and it serves, another CA leaves it
//! refused, and a host that never answers the handshake is failed on the connect deadline rather
//! than at the call's minute.

use std::collections::BTreeMap;
use std::io::Read;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_mcp_client::{Catalog, ServerSpec, Transport};
use letibot_tools::builtins::external::mcp::McpCatalog;
use serde_json::{Value, json};

/// The fixtures are generated once by `fixtures/tls/README.md` and committed: a test that shells
/// out to `openssl` would pass here and fail on a box without it.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

/// The one header a test needs to see came: kept so the assertion is about the value the server
/// read, and never printed by the client.
#[derive(Default)]
struct Seen {
    auth: Option<String>,
}

fn spec(port: u16, ca_file: Option<PathBuf>) -> ServerSpec {
    ServerSpec {
        name: "resolve".into(),
        transport: Transport::Http {
            url: format!("https://127.0.0.1:{port}/mcp"),
            headers: BTreeMap::new(),
            ca_file,
            connect_timeout: Duration::from_secs(5),
        },
        timeout: Duration::from_secs(10),
    }
}

/// The leaf the fixtures hold, and the key it was issued with, both DER: rustls is compiled here
/// without its PEM feature, and the client's side is PEM because that is what a CA file is.
fn server_config() -> rustls::ServerConfig {
    let certs = vec![rustls::pki_types::CertificateDer::from(
        std::fs::read(fixture("leaf-cert.der")).unwrap(),
    )];
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        std::fs::read(fixture("leaf-key.der")).unwrap(),
    ));
    rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .unwrap()
}

/// An MCP server over TLS: `initialize`, `tools/list` and one `whoami` tool, and no GET stream
/// (405), which the spec allows.
fn tls_server() -> (u16, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let config = server_config();
    let accepted = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(tcp) = stream else { return };
            let seen = Arc::clone(&accepted);
            let config = config.clone();
            std::thread::spawn(move || tls_connection(config, tcp, &seen));
        }
    });
    (port, seen)
}

fn tls_connection(config: rustls::ServerConfig, mut tcp: TcpStream, seen: &Mutex<Seen>) {
    let mut conn = rustls::ServerConnection::new(Arc::new(config)).unwrap();
    // The handshake is driven by the first read, which is what a client waiting on an answer does.
    let mut stream = rustls::Stream::new(&mut conn, &mut tcp);
    while let Some((method, auth, body)) = one_request(&mut stream) {
        if method != "POST" {
            let _ =
                stream.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n");
            let _ = stream.flush();
            continue;
        }
        if let Some(auth) = auth {
            *seen.lock().unwrap_or_else(|e| e.into_inner()) = Seen { auth: Some(auth) };
        }
        let answer = match body.get("method").and_then(Value::as_str) {
            Some("initialize") => http(json!({
                "jsonrpc": "2.0",
                "id": body.get("id"),
                "result": {
                    "protocolVersion": letibot_mcp_client::PROTOCOL_VERSION,
                    "capabilities": {},
                    "serverInfo": {"name": "fixture", "version": "0"},
                },
            })),
            Some("tools/list") => http(json!({
                "jsonrpc": "2.0",
                "id": body.get("id"),
                "result": {"tools": [
                    {"name": "whoami", "description": "ok", "inputSchema": {"type": "object"}},
                ]},
            })),
            Some("tools/call") => http(json!({
                "jsonrpc": "2.0",
                "id": body.get("id"),
                "result": {"content": [{"type": "text", "text": "ok"}]},
            })),
            // A notification takes the spec's 202 and carries no answer.
            _ => "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".to_string(),
        };
        if stream.write_all(answer.as_bytes()).is_err() {
            return;
        }
        let _ = stream.flush();
    }
}

fn http(body: Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// One request off the TLS stream: its method, its `Authorization` header and its body. Read a
/// byte at a time so nothing is buffered past the body - the next message rides the same stream,
/// and a reader that read ahead would eat it.
fn one_request(stream: &mut impl Read) -> Option<(String, Option<String>, Value)> {
    let line = read_line(stream)?;
    let method = line.split(' ').next()?.to_string();
    let mut length = 0usize;
    let mut auth = None;
    loop {
        let l = read_line(stream)?;
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':')?;
        match k.to_ascii_lowercase().as_str() {
            "content-length" => length = v.trim().parse().ok()?,
            "authorization" => auth = Some(v.trim().to_string()),
            _ => {}
        }
    }
    let mut raw = vec![0u8; length];
    if length > 0 {
        stream.read_exact(&mut raw).ok()?;
    }
    let body = if raw.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&raw).ok()?
    };
    Some((method, auth, body))
}

fn read_line(stream: &mut impl Read) -> Option<String> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        if stream.read(&mut b).ok()? != 1 {
            return None;
        }
        if b[0] == b'\n' {
            return Some(String::from_utf8_lossy(&out).trim_end().to_string());
        }
        out.push(b[0]);
        if out.len() > 64 << 10 {
            return None;
        }
    }
}

#[test]
fn a_self_signed_server_serves_only_to_the_root_it_was_pinned_with() {
    let (port, _) = tls_server();

    // The system roots: this certificate is nobody's, and that is the answer.
    let cat = Catalog::start(&[spec(port, None)]);
    let failures = cat.failures();
    assert_eq!(failures.len(), 1, "the daemon's roots do not know it");
    assert!(
        !failures[0].why.contains("unreachable"),
        "it answered, so it is a trust failure, not a missing host: {}",
        failures[0].why
    );

    // The CA that signed it: the same server, the same port, and the tools are there.
    let cat = Catalog::start(&[spec(port, Some(fixture("ca-cert.pem")))]);
    assert!(cat.failures().is_empty(), "{:?}", cat.failures());
    assert_eq!(cat.servers()[0].tools[0].name, "whoami");
    assert_eq!(
        cat.call("resolve", "whoami", &json!({})).unwrap().text,
        "ok"
    );
}

#[test]
fn a_different_root_leaves_the_same_server_refused() {
    let (port, _) = tls_server();
    let cat = Catalog::start(&[spec(port, Some(fixture("other-ca-cert.pem")))]);
    let failures = cat.failures();
    assert_eq!(failures.len(), 1, "another CA is not this server's CA");
    assert!(
        !failures[0].why.contains("unreachable"),
        "{}",
        failures[0].why
    );
}

/// The pin is one server's: a spec that names none keeps the system roots, so a second server on
/// the same daemon is not reached through the first one's certificate.
#[test]
fn a_pinned_server_does_not_change_the_roots_another_one_is_verified_with() {
    let (port, _) = tls_server();
    let pinned = spec(port, Some(fixture("ca-cert.pem")));
    let plain = ServerSpec {
        name: "plain".into(),
        ..spec(port, None)
    };
    let cat = Catalog::start(&[pinned, plain]);
    let failures = cat.failures();
    assert_eq!(
        failures.len(),
        1,
        "the unpinned server alone is refused: {failures:?}"
    );
    assert_eq!(failures[0].server, "plain", "{}", failures[0].why);
    assert!(
        !failures[0].why.contains("unreachable"),
        "a trust failure, not a missing host: {}",
        failures[0].why
    );
    assert_eq!(cat.servers().len(), 1, "the pinned server started");
    assert_eq!(cat.servers()[0].name, "resolve");
}

#[test]
fn a_bearer_header_rides_the_pinned_connection_and_stays_out_of_the_spec() {
    let (port, seen) = tls_server();
    let mut s = spec(port, Some(fixture("ca-cert.pem")));
    let token = "Bearer s3cr3t-not-for-logs";
    let headers = match &mut s.transport {
        Transport::Http { headers, .. } => headers,
        other => panic!("{other:?}"),
    };
    headers.insert("Authorization".into(), token.into());
    let cat = Catalog::start(&[s.clone()]);
    assert!(cat.failures().is_empty(), "{:?}", cat.failures());
    assert_eq!(
        cat.call("resolve", "whoami", &json!({})).unwrap().text,
        "ok"
    );
    let said = seen.lock().unwrap_or_else(|e| e.into_inner()).auth.clone();
    assert_eq!(said.as_deref(), Some(token), "the server read the header");
    // A spec printed in a failure or a log says a token is set, never which one.
    let printed = format!("{s:?}");
    assert!(!printed.contains("s3cr3t"), "{printed}");
    assert!(printed.contains("Authorization"), "{printed}");
}

#[test]
fn a_ca_file_that_is_not_there_is_refused_by_name() {
    let (port, _) = tls_server();
    let missing = fixture("no-such-ca.pem");
    let cat = Catalog::start(&[spec(port, Some(missing.clone()))]);
    let failures = cat.failures();
    assert_eq!(failures.len(), 1, "nothing to verify against");
    assert!(
        failures[0].why.contains(&missing.display().to_string()),
        "the refusal names the file: {}",
        failures[0].why
    );
    assert!(failures[0].why.contains("ca_file"), "{}", failures[0].why);
}

/// A socket that opens and then never answers the handshake is the laptop that left the LAN. The
/// connect deadline is what fails it: the call's own timeout is far longer, so reaching that
/// number would mean the separate deadline did not exist.
#[test]
fn a_host_that_never_answers_the_handshake_is_failed_on_the_connect_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // Accepted, and then nothing at all: not a refusal, which would be instant, but silence.
    std::thread::spawn(move || {
        let held: Mutex<Vec<TcpStream>> = Mutex::new(Vec::new());
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            held.lock().unwrap_or_else(|e| e.into_inner()).push(stream);
        }
    });

    let connect = Duration::from_secs(2);
    let mut s = spec(port, Some(fixture("ca-cert.pem")));
    s.timeout = Duration::from_secs(60);
    match &mut s.transport {
        Transport::Http {
            connect_timeout, ..
        } => *connect_timeout = connect,
        other => panic!("{other:?}"),
    }
    let at = Instant::now();
    let cat = Catalog::start(&[s]);
    let took = at.elapsed();
    let failures = cat.failures();
    assert_eq!(failures.len(), 1, "nobody answered the handshake");
    assert!(
        failures[0].why.contains("unreachable (connect timeout)"),
        "{}",
        failures[0].why
    );
    assert!(
        took < connect * 4,
        "the connect deadline, not the call's: {took:?}"
    );
}
