//! `X-Session-Id`: the conversation every request to a door the operator runs names itself by. A
//! router in front of a fleet of one model's instances places a request on this header first and on
//! the body's `prompt_cache_key` second, and a body a proxy rewrites keeps its headers - so the
//! header is said on EVERY request to a `hosting = "self"` door, including one whose cache key the
//! operator turned off. A door we do not run is told nothing at all: its own cache key is a
//! per-instance name, and the session's id is not a fact a third-party API was ever given here.
//!
//! Every assertion reads the HEAD the door was sent, not a field of the provider: the id is only
//! worth anything on the wire.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_transcript::{TranscriptItem, UserPart};

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

/// A chat-completions door on loopback that records the HEAD and the BODY of every round. The
/// door's own `/props` - a `GET`, asked once for a door we host - is not a round and is not
/// recorded, so a request's index is counted from the rounds alone. Named `a_stub` because the test
/// bodies bind the door they open to `stub`, and a binding shadows the function of the same name.
struct Stub {
    url: String,
    heads: Arc<Mutex<Vec<String>>>,
    bodies: Arc<Mutex<Vec<serde_json::Value>>>,
}

fn a_stub() -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let heads = Arc::new(Mutex::new(Vec::new()));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let (kept_heads, kept_bodies) = (heads.clone(), bodies.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let mut length = 0usize;
            let mut head = String::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
                head.push_str(&h);
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            let path = first.split_whitespace().nth(1).unwrap_or("");
            if path.ends_with("/chat/completions") {
                let parsed: serde_json::Value =
                    serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                if parsed.get("messages").is_some() {
                    kept_heads.lock().unwrap().push(head);
                    kept_bodies.lock().unwrap().push(parsed);
                }
            }
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
        }
    });
    Stub { url, heads, bodies }
}

/// A providers.toml of this test's own: the operator's own file must not decide any of this.
fn providers_toml(tag: &str, body: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "letibot-session-header-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("providers.toml");
    std::fs::write(&f, body).unwrap();
    f
}

/// A door entry, `hosting` included only when the test says so.
fn entry(name: &str, url: &str, hosting: Option<&str>) -> String {
    format!(
        "[provider.{name}]\nprotocol = \"chat-completions\"\nkey = \"sk-not-needed\"\n\
         model = \"m\"\nurl = \"{url}\"\n{}",
        match hosting {
            Some(h) => format!("hosting = \"{h}\"\n"),
            None => String::new(),
        }
    )
}

/// One turn, so the head is the one a real round carries.
fn turn(p: &OpenAiProvider) {
    let items = [TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text {
            text: "hello".into(),
        }],
    }];
    let req = TurnRequest {
        system: "be terse",
        tools_json: &[],
        items: &items,
        tail: &[],
        max_output_tokens: Some(64),
        thinking: None,
        json: false,
    };
    p.complete(&req, &mut |_| StreamFlow::Continue)
        .expect("the stub answers");
}

fn door(name: &str, file: &std::path::Path) -> &'static letibot_provider::Preset {
    letibot_provider::registry::lookup(name, Some(file)).expect("the door is in the file")
}

fn provider(preset: &'static letibot_provider::Preset, file: &std::path::Path) -> OpenAiProvider {
    let creds = letibot_provider::keys::resolve(preset, None, Some(file)).expect("a key");
    OpenAiProvider::new(preset, None, creds)
}

/// The `X-Session-Id` the nth request carried, if any.
fn header(heads: &Arc<Mutex<Vec<String>>>, n: usize) -> Option<String> {
    let all = heads.lock().unwrap();
    let head = all.get(n)?;
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("x-session-id")
                .then(|| value.trim().to_string())
        })
        .filter(|v| !v.is_empty())
}

/// The body's `prompt_cache_key` on the nth request, if any.
fn body_key(bodies: &Arc<Mutex<Vec<serde_json::Value>>>, n: usize) -> Option<String> {
    let all = bodies.lock().unwrap();
    all.get(n)
        .and_then(|b| b.get("prompt_cache_key"))
        .and_then(|k| k.as_str())
        .map(str::to_string)
}

/// A door the operator runs names the conversation on every request, and does it with the
/// session's own id - the value a router pins a prefix on, and the one a restart keeps.
#[test]
fn a_door_the_operator_hosts_names_the_session() {
    let stub = a_stub();
    let f = providers_toml("self", &entry("darwin", &stub.url, Some("self")));
    let preset = door("darwin", &f);
    for session in ["s-alpha", "s-beta"] {
        turn(
            &provider(preset, &f)
                .with_self_hosted(true)
                .with_session(session),
        );
    }
    assert_eq!(
        header(&stub.heads, 0).as_deref(),
        Some("s-alpha"),
        "a door we host names its session: {:?}",
        stub.heads.lock().unwrap()[0]
    );
    assert_eq!(header(&stub.heads, 1).as_deref(), Some("s-beta"));
    assert_eq!(
        body_key(&stub.bodies, 0).as_deref(),
        Some("s-alpha"),
        "and the body still carries the same value the router reads second"
    );
}

/// `cache_key = false` is the operator's word about the CACHE, and the header is not the cache: a
/// conversation with no prefix to reuse is still one conversation's request. Before this, turning
/// the key off silenced the header too, so every row of the router's journal went anonymous.
#[test]
fn a_door_with_its_cache_key_off_still_names_the_session() {
    let stub = a_stub();
    let f = providers_toml(
        "off",
        &format!(
            "{}cache_key = false\n",
            entry("darwin", &stub.url, Some("self"))
        ),
    );
    let preset = door("darwin", &f);
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-alpha"),
    );
    assert!(
        stub.bodies.lock().unwrap()[0]
            .get("prompt_cache_key")
            .is_none(),
        "cache_key = false still sends no key: {:?}",
        stub.bodies.lock().unwrap()[0]
    );
    assert_eq!(
        header(&stub.heads, 0).as_deref(),
        Some("s-alpha"),
        "and the header is still there: {:?}",
        stub.heads.lock().unwrap()[0]
    );
}

/// A cloud door is told nothing, whatever its body carries. This is the case that used to send the
/// instance's name in the session header: a metered door's key is `letibot-<pid>-<n>`, minted for
/// ITS cache, and an operator's session id has no business on a third party's wire.
#[test]
fn a_cloud_door_is_never_told_the_session() {
    let stub = a_stub();
    let metered = format!(
        "{}cache_key = true\n",
        entry("mykimi", &stub.url, Some("remote"))
    );
    let f = providers_toml("cloud", &metered);
    let preset = door("mykimi", &f);
    turn(&provider(preset, &f).with_session("s-alpha"));
    assert_eq!(
        header(&stub.heads, 0),
        None,
        "a metered door gets no session header: {:?}",
        stub.heads.lock().unwrap()[0]
    );
    assert!(
        body_key(&stub.bodies, 0).is_some(),
        "and its own cache key is untouched - this change is about the header alone"
    );
}

/// A door on loopback that was never declared `hosting = "self"` is not the operator's fleet, and a
/// door with no session behind it has no name to give. Both send neither half.
#[test]
fn a_door_that_is_not_ours_or_has_no_session_says_nothing() {
    let stub = a_stub();
    let f = providers_toml("bare", &entry("local", &stub.url, None));
    let preset = door("local", &f);
    turn(&provider(preset, &f).with_session("s-alpha"));
    assert_eq!(
        header(&stub.heads, 0),
        None,
        "not our fleet, no header: {:?}",
        stub.heads.lock().unwrap()[0]
    );

    let stub2 = a_stub();
    let f2 = providers_toml("nameless", &entry("darwin2", &stub2.url, Some("self")));
    let preset2 = door("darwin2", &f2);
    turn(&provider(preset2, &f2).with_self_hosted(true));
    assert_eq!(
        header(&stub2.heads, 0),
        None,
        "our fleet, but no session to name: {:?}",
        stub2.heads.lock().unwrap()[0]
    );
}
