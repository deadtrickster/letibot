//! A door the operator runs takes no key when none is set: `hosting = "self"` is what resolves
//! a key that is not there, and what keeps `Authorization` off the wire entirely. A metered door
//! without a key still refuses, naming the variable and the file a key would come from.
//!
//! Every assertion reads the request the stub was SENT: a header is only absent on the wire.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::Preset;
use letibot_provider::keys::{self, KeyError};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::registry;
use letibot_transcript::{TranscriptItem, UserPart};

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
 data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
 data: [DONE]\n\n";

/// One round as the stub saw it: the request line with every header, and the body.
struct Seen {
    head: String,
    body: serde_json::Value,
}

/// A chat-completions door on loopback that records every ROUND it was sent. The `/props` a door
/// we host may ask is not a round, so only a body carrying `messages` is kept.
fn stub() -> (String, Arc<Mutex<Vec<Seen>>>) {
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
            let mut head = String::new();
            let _ = reader.read_line(&mut head);
            let mut length = 0usize;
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
            let parsed: serde_json::Value =
                serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
            if parsed.get("messages").is_some() {
                kept.lock().unwrap().push(Seen { head, body: parsed });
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

/// A providers.toml of this test's own: the operator's file must not decide any of this.
fn providers_toml(tag: &str, body: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "letibot-keyless-self-hosted-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("providers.toml");
    std::fs::write(&f, body).unwrap();
    f
}

fn door(name: &str, file: &Path) -> &'static Preset {
    registry::lookup(name, Some(file)).expect("the door is in the file")
}

/// One turn, so the door's request is a real round rather than a hand-built one.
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

/// The one round the stub was sent, as its request line and headers.
fn only_round(seen: &Arc<Mutex<Vec<Seen>>>) -> String {
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "expected one round, saw {}", seen.len());
    assert!(
        seen[0].body.get("messages").is_some(),
        "the request was not a round: {:?}",
        seen[0].body
    );
    seen[0].head.to_ascii_lowercase()
}

/// A LAN llama/strata server takes no key, and the operator's entry says so by being self-hosted.
/// It must resolve, and the request must carry no `Authorization` at all - not an empty Bearer,
/// which is a header a proxy in front of the server would still read as a key attempt.
#[test]
fn a_self_hosted_door_with_no_key_resolves_and_sends_no_authorization() {
    let (url, seen) = stub();
    let f = providers_toml(
        "keyless",
        &format!(
            "[provider.strata]\nprotocol = \"chat-completions\"\nmodel = \"m\"\n\
             url = \"{url}\"\nhosting = \"self\"\n"
        ),
    );
    let preset = door("strata", &f);
    let creds =
        keys::resolve(preset, None, Some(&f)).expect("a door the operator hosts needs no key");
    assert!(
        creds.key.is_empty(),
        "a keyless door resolves to no key, got {:?}",
        creds.key
    );
    turn(&OpenAiProvider::new(preset, None, creds).with_self_hosted(true));
    let head = only_round(&seen);
    assert!(
        !head.contains("authorization"),
        "a door we host and gave no key sends no Authorization header: {head}"
    );
}

/// The other half of the same rule: a key the operator DID set is still sent, so "no key needed"
/// never becomes "no key used".
#[test]
fn a_self_hosted_door_that_has_a_key_still_sends_it() {
    let (url, seen) = stub();
    let f = providers_toml(
        "keyed",
        &format!(
            "[provider.strata]\nprotocol = \"chat-completions\"\nmodel = \"m\"\nkey = \"sk-lan\"\n\
             url = \"{url}\"\nhosting = \"self\"\n"
        ),
    );
    let preset = door("strata", &f);
    let creds = keys::resolve(preset, None, Some(&f)).expect("the key in the file resolves");
    turn(&OpenAiProvider::new(preset, None, creds).with_self_hosted(true));
    let head = only_round(&seen);
    assert!(
        head.contains("authorization: bearer sk-lan"),
        "a key the operator set still goes: {head}"
    );
}

/// A metered door has no such licence: no key is a refusal naming the variable, the flag and the
/// file, and nothing is ever sent.
#[test]
fn a_remote_door_with_no_key_still_refuses() {
    let (url, seen) = stub();
    let f = providers_toml(
        "remote",
        &format!(
            "[provider.cloud]\nprotocol = \"chat-completions\"\nmodel = \"m\"\nurl = \"{url}\"\n"
        ),
    );
    let preset = door("cloud", &f);
    match keys::resolve(preset, None, Some(&f)) {
        Err(KeyError::Missing {
            provider,
            env,
            file,
        }) => {
            assert_eq!(provider, "cloud");
            assert_eq!(env, "CLOUD_API_KEY");
            assert_eq!(file, f);
        }
        other => panic!("a metered door with no key must refuse, got {other:?}"),
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing was sent for a door that refused"
    );
}
