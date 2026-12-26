//! `X-Llama-Priority`: which of the box's server queues a chat-completions request joins. The
//! scheduler reads it - `interactive` while a person is waiting on the answer, `batch` for work
//! nobody is watching, and **no header at all counts as `interactive`** - so on a door the operator
//! runs (`hosting = "self"`) the header is present on EVERY request, and a remote API is told
//! nothing.
//!
//! Every assertion reads the HEAD the door was sent, not a field of the provider: the class is only
//! worth anything on the wire.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::priority::{Priority, Waiting};
use letibot_transcript::{TranscriptItem, UserPart};

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

/// A chat-completions door on loopback that records the HEAD of every round, one line per header.
/// The door's own `/props` - a `GET`, asked once for a door we host - is not a round and is not
/// recorded, so the index of a request is counted from the rounds alone.
fn stub() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let heads = Arc::new(Mutex::new(Vec::new()));
    let kept = heads.clone();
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
                kept.lock().unwrap().push(head);
            }
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
        }
    });
    (url, heads)
}

/// A providers.toml of this test's own: the operator's own file must not decide any of this.
fn providers_toml(tag: &str, body: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "letibot-priority-header-{}-{tag}",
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

/// One turn, so the door's head is the one a real round carries.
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

fn always(priority: Priority) -> Waiting {
    Waiting::new(move || priority)
}

/// One round as the listener recorded it: its head, and its body.
type Posts = Arc<Mutex<Vec<(String, String)>>>;

/// A chat-completions door on loopback that records the HEAD and the BODY of every round, so
/// one test can hold the header and the body's `priority` field together.
fn posting() -> (String, Posts) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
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
                kept.lock()
                    .unwrap()
                    .push((head, String::from_utf8_lossy(&body).into_owned()));
            }
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
        }
    });
    (url, seen)
}

/// The `X-Llama-Priority` the nth request carried, if any.
fn priority(heads: &Arc<Mutex<Vec<String>>>, n: usize) -> Option<String> {
    let all = heads.lock().unwrap();
    let head = all.get(n)?;
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("x-llama-priority")
                .then(|| value.trim().to_string())
        })
        .filter(|v| !v.is_empty())
}

/// A head is a person with the conversation drawn: the answer is being waited for, so the request
/// must not queue behind a batch. This is the reading the daemon takes from `Hub::attached_heads`.
#[test]
fn a_turn_a_person_is_waiting_on_is_interactive() {
    let (url, heads) = stub();
    let f = providers_toml("head", &entry("darwin", &url, Some("self")));
    let preset = door("darwin", &f);
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-alpha")
            .with_class("agent")
            .with_waiting(always(Priority::Interactive)),
    );
    assert_eq!(
        priority(&heads, 0).as_deref(),
        Some("interactive"),
        "a head attached is somebody waiting: {:?}",
        heads.lock().unwrap()[0]
    );
}

/// A child nobody is watching - a subagent, a queue session - is work for the fleet, and it must
/// not take a seat an operator's turn is waiting on.
#[test]
fn a_headless_childrens_turn_is_batch() {
    let (url, heads) = stub();
    let f = providers_toml("child", &entry("darwin", &url, Some("self")));
    let preset = door("darwin", &f);
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-child")
            .with_class("agent")
            .with_waiting(Waiting::nobody()),
    );
    assert_eq!(
        priority(&heads, 0).as_deref(),
        Some("batch"),
        "no head attached and nobody waiting: {:?}",
        heads.lock().unwrap()[0]
    );
}

/// A judgement, a guard brief, a compaction summary: a call made ABOUT a session. Nobody waits for
/// its answer, and the session's own state cannot make it interactive.
#[test]
fn a_side_call_is_batch_whatever_the_session_is_doing() {
    let (url, heads) = stub();
    let f = providers_toml("side", &entry("darwin", &url, Some("self")));
    let preset = door("darwin", &f);
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-alpha-judge")
            .with_class("judge")
            .with_waiting(always(Priority::Interactive)),
    );
    assert_eq!(
        priority(&heads, 0).as_deref(),
        Some("batch"),
        "a judge is never what a person is waiting for: {:?}",
        heads.lock().unwrap()[0]
    );
}

/// A remote API has one queue and no priority to give a request: the header would be a field it
/// never asked for. This is the same flag `prompt_cache_key` turns on.
#[test]
fn a_remote_door_is_told_nothing() {
    let (url, heads) = stub();
    let f = providers_toml("remote", &entry("darwin", &url, Some("remote")));
    let preset = door("darwin", &f);
    turn(
        &provider(preset, &f)
            .with_session("s-alpha")
            .with_class("agent")
            .with_waiting(always(Priority::Interactive)),
    );
    assert_eq!(
        priority(&heads, 0),
        None,
        "a remote door never gets this header: {:?}",
        heads.lock().unwrap()[0]
    );
}

/// A loopback door that is not `hosting = "self"` is not the operator's fleet either, and a door
/// whose caller said nothing claims nothing rather than guessing. (A door WE host is the other
/// case: see `an_unattended_request_says_batch_rather_than_saying_nothing`.)
#[test]
fn a_door_that_was_told_nothing_sends_no_priority() {
    let (url, heads) = stub();
    let f = providers_toml("bare", &entry("local", &url, None));
    let preset = door("local", &f);
    turn(
        &provider(preset, &f)
            .with_session("s-alpha")
            .with_class("agent")
            .with_waiting(always(Priority::Interactive)),
    );
    assert_eq!(
        priority(&heads, 0),
        None,
        "not our fleet, no header: {:?}",
        heads.lock().unwrap()[0]
    );
}

/// The scheduler counts a request with NO header as `interactive`, so on a door the operator runs
/// the header is present on every unattended request. Each of these was sent with no header at all
/// and joined the front queue: a bridged or packaged seat's turn (a reading that always says
/// batch), a turn nobody installed a reading for, a summary round on the session's own door, and a
/// call made ABOUT the session however busy that session is.
#[test]
fn an_unattended_request_says_batch_rather_than_saying_nothing() {
    let (url, heads) = stub();
    let f = providers_toml("loud", &entry("darwin", &url, Some("self")));
    let preset = door("darwin", &f);
    let shapes: [(&str, OpenAiProvider); 4] = [
        (
            "a bridge's or a package's seat waits for nobody",
            provider(preset, &f)
                .with_self_hosted(true)
                .with_session("s-package")
                .with_class("agent")
                .with_waiting(Waiting::nobody()),
        ),
        (
            "a turn nobody installed a reading for",
            provider(preset, &f)
                .with_self_hosted(true)
                .with_session("s-bare")
                .with_class("agent"),
        ),
        (
            "a compaction summary's round on the session's own door",
            provider(preset, &f)
                .with_self_hosted(true)
                .with_session("s-fold")
                .with_class("agent")
                .with_waiting(always(Priority::Batch)),
        ),
        (
            "a call made ABOUT the session, whatever its reading says",
            provider(preset, &f)
                .with_self_hosted(true)
                .with_session("s-guard")
                .with_class("guard")
                .with_waiting(always(Priority::Interactive)),
        ),
    ];
    for (n, (what, door)) in shapes.iter().enumerate() {
        turn(door);
        assert_eq!(
            priority(&heads, n).as_deref(),
            Some("batch"),
            "{what} must say `batch`, not say nothing: {:?}",
            heads.lock().unwrap()[n]
        );
    }
}

/// `priority = "batch"` in providers.toml holds a door's agent turns in the batch queue even while
/// a head is attached, so short calls on the same server go first. A word the file does not know
/// refuses the entry by name.
#[test]
fn a_door_the_file_pins_claims_its_pin_whoever_is_waiting() {
    let (url, heads) = stub();
    let f = providers_toml(
        "pinned",
        &format!(
            "{}priority = \"batch\"\n",
            entry("qwen", &url, Some("self"))
        ),
    );
    let preset = door("qwen", &f);
    let pin = letibot_provider::registry::priority("qwen", Some(&f));
    assert_eq!(pin, Some(Priority::Batch));
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-alpha")
            .with_class("agent")
            .with_waiting(always(Priority::Interactive))
            .with_priority(pin),
    );
    assert_eq!(
        priority(&heads, 0).as_deref(),
        Some("batch"),
        "{:?}",
        heads.lock().unwrap()[0]
    );

    let bad = providers_toml(
        "pinned-bad",
        &format!(
            "{}priority = \"urgent\"\n",
            entry("qwen", &url, Some("self"))
        ),
    );
    let refused = letibot_provider::registry::lookup("qwen", Some(&bad))
        .expect_err("an unknown word refuses the entry");
    assert!(refused.contains("priority"), "{refused}");
}

/// The body's `priority` field rides beside the header: a batch claim on a door we host says
/// `background` in the body and `batch` in the header, and neither an interactive claim nor a
/// remote door writes the field.
#[test]
fn a_batch_claim_says_background_in_the_body_beside_the_header() {
    let (url, posts) = posting();
    let f = providers_toml("pair", &entry("darwin", &url, Some("self")));
    let preset = door("darwin", &f);
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-batch")
            .with_class("agent")
            .with_waiting(Waiting::nobody()),
    );
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-interactive")
            .with_class("agent")
            .with_waiting(always(Priority::Interactive)),
    );
    let remote_file = providers_toml("pair-remote", &entry("darwin", &url, Some("remote")));
    let remote = door("darwin", &remote_file);
    turn(
        &provider(remote, &remote_file)
            .with_session("s-remote")
            .with_class("agent")
            .with_waiting(always(Priority::Interactive)),
    );

    let all = posts.lock().unwrap();
    let header = |n: usize| -> Option<String> {
        all[n].0.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("x-llama-priority")
                .then(|| value.trim().to_string())
        })
    };
    let body: Vec<serde_json::Value> = all
        .iter()
        .map(|(_, b)| serde_json::from_str(b).expect("the round posted JSON"))
        .collect();
    assert_eq!(header(0).as_deref(), Some("batch"), "{:?}", all[0].0);
    assert_eq!(
        body[0].get("priority").and_then(|v| v.as_str()),
        Some("background"),
        "the header and the body say the same thing: {}",
        all[0].1
    );
    assert_eq!(header(1).as_deref(), Some("interactive"), "{:?}", all[1].0);
    assert!(
        body[1].get("priority").is_none(),
        "an interactive claim writes nothing in the body: {}",
        all[1].1
    );
    assert_eq!(
        header(2),
        None,
        "a remote door gets no header: {:?}",
        all[2].0
    );
    assert!(
        body[2].get("priority").is_none(),
        "and no body field either: {}",
        all[2].1
    );
}
