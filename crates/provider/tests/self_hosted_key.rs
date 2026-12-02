//! `prompt_cache_key`: what a door the operator hosts keys its cache on, and what a metered one
//! keeps doing. A router in front of a fleet of one model's instances keeps a conversation where
//! its prefix is; the value it reads is the SESSION's id, so the conversation stays put across a
//! restart, a compaction and a reseat - none of which a per-instance name survives.
//!
//! Every assertion here reads the body the door was SENT, not a field of the provider: the key is
//! only worth anything on the wire.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_transcript::{TranscriptItem, UserPart};

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

/// A chat-completions door on loopback that records every ROUND it was sent. A `GET` - the door's
/// own `/props`, asked once for a door we host - is recorded too, so the index of a round is
/// counted from the rounds alone rather than from what arrived first.
fn stub() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let kept = bodies.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let mut length = 0usize;
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            let parsed: serde_json::Value =
                serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            if path.ends_with("/chat/completions") && parsed.get("messages").is_some() {
                kept.lock().unwrap().push(parsed);
            }
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
        }
    });
    (url, bodies)
}

/// A providers.toml of this test's own: the operator's own file must not decide any of this.
fn providers_toml(tag: &str, body: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "letibot-self-hosted-key-{}-{tag}",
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

/// One turn, so the door's body is a real round rather than a hand-built one.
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

/// The key the last request carried, read off the body.
fn sent(bodies: &Arc<Mutex<Vec<serde_json::Value>>>, n: usize) -> Option<String> {
    let all = bodies.lock().unwrap();
    all.get(n)
        .and_then(|b| b.get("prompt_cache_key"))
        .and_then(|k| k.as_str())
        .map(str::to_string)
}

/// A door the operator hosts keys on the SESSION, and defaults on: two conversations are two
/// keys, and the same conversation is the same key however many times the provider is built.
#[test]
fn a_door_the_operator_hosts_keys_on_the_session() {
    let (url, bodies) = stub();
    let f = providers_toml("self", &entry("darwin", &url, Some("self")));
    let preset = door("darwin", &f);

    // Two sessions, and the same session twice - which is what a restart of the daemon makes.
    for session in ["s-alpha", "s-beta", "s-alpha"] {
        turn(
            &provider(preset, &f)
                .with_self_hosted(true)
                .with_session(session),
        );
    }
    assert_eq!(
        sent(&bodies, 0).as_deref(),
        Some("s-alpha"),
        "a door we host sends the session's id: {:?}",
        bodies.lock().unwrap()[0]
    );
    assert_eq!(sent(&bodies, 1).as_deref(), Some("s-beta"));
    assert_eq!(
        sent(&bodies, 2).as_deref(),
        Some("s-alpha"),
        "the same session, built again, is the same key - the one thing a per-instance name is not"
    );
    assert_ne!(
        sent(&bodies, 0),
        sent(&bodies, 1),
        "two conversations are two cache keys"
    );
}

/// `cache_key = false` is the operator's word and it wins: a door we host sends nothing.
#[test]
fn an_operator_who_turns_the_key_off_gets_no_key() {
    let (url, bodies) = stub();
    let f = providers_toml(
        "off",
        &format!("{}cache_key = false\n", entry("darwin", &url, Some("self"))),
    );
    let preset = door("darwin", &f);
    turn(
        &provider(preset, &f)
            .with_self_hosted(true)
            .with_session("s-alpha"),
    );
    assert!(
        bodies.lock().unwrap()[0].get("prompt_cache_key").is_none(),
        "cache_key = false sends nothing: {:?}",
        bodies.lock().unwrap()[0]
    );
}

/// Kimi's spelling is unchanged: a metered door keeps `letibot-<pid>-<counter>`, one per instance,
/// and two instances are two keys. Its own client sends the session id; this build has none to
/// give it on a metered door, which is why the instance's name is what goes.
#[test]
fn a_metered_kimi_door_keeps_the_per_instance_key() {
    let (url, bodies) = stub();
    let f = providers_toml(
        "kimi",
        &format!(
            "{}cache_key = true\n",
            entry("mykimi", &url, Some("remote"))
        ),
    );
    let preset = door("mykimi", &f);
    // A session is offered and is NOT what a metered door sends.
    turn(&provider(preset, &f).with_session("s-alpha"));
    turn(&provider(preset, &f).with_session("s-alpha"));

    let first = sent(&bodies, 0).expect("a metered door with cache_key keeps sending one");
    let second = sent(&bodies, 1).expect("and so does the next instance");
    let pid = std::process::id().to_string();
    for key in [&first, &second] {
        let rest = key
            .strip_prefix(&format!("letibot-{pid}-"))
            .unwrap_or_else(|| panic!("`{key}` is not `letibot-<pid>-<counter>`"));
        assert!(
            rest.parse::<u64>().is_ok(),
            "the counter is a number: `{key}`"
        );
    }
    assert_ne!(first, second, "one key per provider instance");
    assert_ne!(
        first, "s-alpha",
        "a metered door does not key on the session: its cache is billed, not routed"
    );
}

/// A door that is neither: loopback is not `hosting = "self"`. This is the rule the whole change
/// rests on - the flag, never the address, decides what a request carries.
#[test]
fn a_loopback_door_that_is_not_self_hosted_sends_no_key() {
    let (url, bodies) = stub();
    let f = providers_toml("loopback", &entry("local", &url, None));
    let preset = door("local", &f);
    turn(&provider(preset, &f).with_session("s-alpha"));
    assert!(
        bodies.lock().unwrap()[0].get("prompt_cache_key").is_none(),
        "a metered door with no cache_key of its own sends nothing, loopback or not: {:?}",
        bodies.lock().unwrap()[0]
    );
}
