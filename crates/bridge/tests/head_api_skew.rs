//! head-api over a daemon still on an older build: the session it holds is listed and answered,
//! marked `stale` with the daemon's protocol, and never `404 no exposed session` - however the
//! client spells the `@` in the path.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use letibot_bridge::head_api;
use letibot_sessionlog::protocol::ServerFrame;
use letibot_sessionlog::registry::SessionBrief;
use letibot_tokencore::store::{SessionRecord, Store};
use serde_json::Value;

const HOST: &str = "testbox";
const TOKEN: &str = "tok-skew-not-a-real-one";
const SESSION: &str = "s-skewed";
const OLD: u32 = letibot_sessionlog::PROTOCOL_VERSION - 2;

/// A daemon of an older build at `socket`: each attach is answered with a `Hello` naming `OLD`
/// and the one session, live, then the connection is held until the head goes.
fn old_daemon(socket: &Path, workspace: &str) {
    let listener = UnixListener::bind(socket).expect("the socket");
    let brief = SessionBrief {
        session_id: SESSION.into(),
        title: "artifacts".into(),
        created_ms: 1,
        status: Default::default(),
        wiring: letibot_sessionlog::registry::SessionWiring {
            workspace: workspace.to_string(),
            ..Default::default()
        },
        live: true,
        stored_items: 0,
        parent_session_id: None,
        context_tokens: None,
        context_cached: None,
        stored_end: None,
        nags_paused: None,
        waits_on_operator: 0,
        pending: Vec::new(),
        slug: String::new(),
        origin: Default::default(),
        moved_ms: 0,
        role: String::new(),
        shadow: None,
        forked_from: None,
    };
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let brief = brief.clone();
            std::thread::spawn(move || {
                let mut w = conn.try_clone().unwrap();
                let mut r = BufReader::new(conn);
                let mut line = String::new();
                if r.read_line(&mut line).is_err() || line.is_empty() {
                    return;
                }
                let hello = ServerFrame::Hello {
                    protocol_version: OLD,
                    session_id: SESSION.into(),
                    head_id: "h-old".into(),
                    dropped: 0,
                    snapshot: None,
                    resumed_from: None,
                    scrubbed: Default::default(),
                    wiring: Default::default(),
                    sessions: vec![brief],
                };
                let _ = writeln!(w, "{}", serde_json::to_string(&hello).unwrap());
                let mut rest = String::new();
                while r.read_line(&mut rest).is_ok_and(|n| n > 0) {
                    rest.clear();
                }
            });
        }
    });
}

fn call(addr: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer \
         {TOKEN}\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).expect("an answer");
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or(("", &raw));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

#[test]
fn a_session_on_an_older_daemon_is_listed_stale_and_answered_by_an_encoded_name() {
    let dir = std::env::temp_dir().join(format!("lb-head-api-skew-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (ws, rundir) = (dir.join("ws"), dir.join("run"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&rundir).unwrap();
    let store_path = dir.join("sessions.db");
    let store = Store::open(&store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: SESSION.into(),
            title: Some("artifacts".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: ws.display().to_string(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("the session row");
    store.set_remote_control(SESSION, true).expect("exposed");
    drop(store);
    let socket = rundir.join(format!("{}.sock", letibot_bridge::daemon::key(&ws)));
    old_daemon(&socket, &ws.display().to_string());

    let tokens = dir.join("tokens");
    std::fs::write(&tokens, format!("alice {TOKEN} 2026-12-21 owner\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server = Arc::new(head_api::Server::new(
        head_api::read_tokens(&tokens).expect("the token"),
        store_path,
        rundir,
        HOST.into(),
    ));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || head_api::serve(listener, server));

    let (status, models) = call(addr, "GET", "/v1/models");
    assert_eq!(status, 200, "{models}");
    let row = models["data"]
        .as_array()
        .and_then(|d| d.iter().find(|m| m["session_id"] == SESSION))
        .unwrap_or_else(|| panic!("the session on the older daemon is listed: {models}"));
    assert_eq!(row["id"], format!("artifacts@{HOST}"));
    assert_eq!(row["state"], "running", "{row}");
    assert_eq!(row["stale"], true, "{row}");
    assert_eq!(row["daemon_protocol"], OLD, "{row}");
    assert!(
        row["stale_note"]
            .as_str()
            .is_some_and(|n| n.contains("older build") && n.contains("restarts when idle")),
        "{row}"
    );

    // The chat encodes the `@`; the status route answers it, never a 404.
    for name in [format!("artifacts@{HOST}"), format!("artifacts%40{HOST}")] {
        let (status, body) = call(addr, "GET", &format!("/v1/sessions/{name}/status"));
        assert_eq!(status, 200, "{name}: {body}");
        assert_eq!(body["stale"], true, "{name}: {body}");
        assert_eq!(body["daemon_protocol"], OLD, "{name}: {body}");
        let (status, body) = call(addr, "GET", &format!("/v1/sessions/{name}/modes"));
        assert_eq!(status, 200, "{name}: {body}");
    }
    let (status, body) = call(addr, "GET", &format!("/v1/sessions/nobody%40{HOST}/status"));
    assert_eq!(status, 404, "an unknown name is still not found: {body}");
    let _ = std::fs::remove_dir_all(&dir);
}
