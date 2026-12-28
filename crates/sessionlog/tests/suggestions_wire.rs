//! The suggestions frame, added the additive way: a head declares `suggestions_v1`, the daemon
//! echoes it, and only then may the head ask. `list_suggestions` is answered with `suggestions`
//! straight from the source, and the ask names how many rows the head will draw.
//! (`docs/suggest-next.md`)

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use letibot_sessionlog::event::Suggestion;
use letibot_sessionlog::registry::{Registry, SessionSource, SessionWiring, StoredBrief};
use letibot_sessionlog::server::serve_registry;
use serde_json::json;

const SESSION: &str = "s-suggest";

fn socket_path(tag: &str) -> std::path::PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-sugg-{tag}-{}-{n}.sock",
        std::process::id()
    ))
}

/// A source that offers two suggestions and records what it was asked for.
struct Offered {
    asked: std::sync::Mutex<Vec<(String, usize, Vec<String>)>>,
}

impl SessionSource for Offered {
    fn list(&self) -> Vec<StoredBrief> {
        Vec::new()
    }

    fn suggestions(&self, session_id: &str, n: usize, live: &[String]) -> Vec<Suggestion> {
        self.asked
            .lock()
            .unwrap()
            .push((session_id.to_string(), n, live.to_vec()));
        vec![Suggestion {
            id: "todo:TODO.md#R900".into(),
            source: "todo".into(),
            title: "R900 an example row".into(),
            brief: "Do the thing. Re-check it is open.".into(),
            model: "deepseek/deepseek-flash".into(),
            placement: "host worktree off origin/main".into(),
            age_ms: 60_000,
            blocks: 2,
        }]
    }
}

/// Attach, optionally ask, and read frames until the daemon goes quiet.
fn talk(
    socket: &std::path::Path,
    features: serde_json::Value,
    ask: Option<serde_json::Value>,
) -> Vec<serde_json::Value> {
    let mut out = UnixStream::connect(socket).expect("the daemon's socket");
    out.set_read_timeout(Some(Duration::from_millis(1500)))
        .expect("a read timeout");
    let mut lines = BufReader::new(out.try_clone().expect("a second handle"));
    let mut write = |v: serde_json::Value| {
        let mut line = serde_json::to_string(&v).expect("a frame serialises");
        line.push('\n');
        out.write_all(line.as_bytes()).expect("the head writes");
    };
    write(json!({
        "frame": "attach",
        "protocol_version": 79,
        "session_id": SESSION,
        "since_seq": 0,
        "kind": "tui",
        "identity": "rano",
        "caps": { "queue": 64, "can_decide": false, "features": features },
    }));
    if let Some(a) = ask {
        write(a);
    }
    let mut said = Vec::new();
    loop {
        let mut l = String::new();
        match lines.read_line(&mut l) {
            Ok(0) | Err(_) => break,
            Ok(_) if l.trim().is_empty() => continue,
            Ok(_) => said.push(serde_json::from_str(l.trim()).expect("the daemon writes a frame")),
        }
    }
    said
}

fn registry_with(asked: std::sync::Mutex<Vec<(String, usize, Vec<String>)>>) -> Registry {
    let r = Registry::new();
    r.create(SESSION, "", SessionWiring::default())
        .expect("a fresh registry takes the session");
    r.set_source(Arc::new(Offered { asked }));
    r
}

#[test]
fn a_head_that_declares_suggestions_v1_gets_it_echoed() {
    let r = registry_with(std::sync::Mutex::new(Vec::new()));
    let server = serve_registry(r, socket_path("echo")).expect("the socket binds");
    let frames = talk(server.path(), json!(["suggestions_v1"]), None);
    let answer = frames
        .iter()
        .find(|f| f["frame"] == "features")
        .unwrap_or_else(|| panic!("a head that asked waits for the answer: {frames:#?}"));
    assert_eq!(
        answer["accepted"],
        json!(["suggestions_v1"]),
        "{answer}"
    );
}

#[test]
fn list_suggestions_is_answered_from_the_source_with_the_asked_count() {
    let asked = std::sync::Mutex::new(Vec::new());
    let r = registry_with(asked.clone());
    let server = serve_registry(r.clone(), socket_path("ask")).expect("the socket binds");
    let frames = talk(
        server.path(),
        json!(["suggestions_v1"]),
        Some(json!({ "frame": "list_suggestions", "n": 3 })),
    );
    let answer = frames
        .iter()
        .find(|f| f["frame"] == "suggestions")
        .unwrap_or_else(|| panic!("the ask is answered with a suggestions frame: {frames:#?}"));
    assert_eq!(answer["suggestions"][0]["id"], json!("todo:TODO.md#R900"));
    assert_eq!(answer["suggestions"][0]["blocks"], json!(2));
    assert!(
        answer["at_ms"].as_u64().unwrap_or(0) > 0,
        "the answer stamps its own now: {answer}"
    );
    let seen = asked.lock().unwrap().clone();
    assert_eq!(
        seen.first().map(|(id, n, _)| (id.as_str(), *n)),
        Some((SESSION, 3)),
        "the source is asked for the session and the count the head named"
    );
    assert!(
        seen.first().is_some_and(|(_, _, live)| live.iter().any(|s| s == SESSION)),
        "the source is handed the live session ids: {seen:?}"
    );
}

#[test]
fn a_missing_n_reads_as_five_and_the_frames_round_trip() {
    let ask: letibot_sessionlog::protocol::ClientFrame =
        serde_json::from_str(r#"{"frame":"list_suggestions"}"#).expect("n defaults");
    assert_eq!(
        ask,
        letibot_sessionlog::protocol::ClientFrame::ListSuggestions { n: 5 }
    );
    let line =
        serde_json::to_string(&letibot_sessionlog::protocol::ServerFrame::Suggestions {
            at_ms: 123,
            suggestions: vec![Suggestion {
                id: "gate:target:x:main:abc".into(),
                source: "gate".into(),
                title: "main is red at abc".into(),
                brief: "fix it".into(),
                model: "m".into(),
                placement: "host worktree off origin/main".into(),
                age_ms: 9,
                blocks: 4,
            }],
        })
        .expect("the answer serialises");
    let back: letibot_sessionlog::protocol::ServerFrame =
        serde_json::from_str(&line).expect("it reads back");
    let letibot_sessionlog::protocol::ServerFrame::Suggestions { at_ms, suggestions } = back
    else {
        panic!("the frame is Suggestions")
    };
    assert_eq!(at_ms, 123);
    assert_eq!(suggestions[0].source, "gate");
}
