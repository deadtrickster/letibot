//! A provider-trouble notice must not outlive the trouble it named. When the door answers again -
//! a request here, or a request or probe in ANOTHER session on the same door - the session that
//! holds the standing notice is told, so a chip stops saying a provider is down that is not.

use std::sync::{Arc, Mutex};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Dialect, Parts, Sessions};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::registry::Registry;

mod support;

use support::stub::{answer_probe, is_probe, read_request};

/// The session that fails on the dead door and keeps the notice standing.
const FIRST: &str = "s-notice-first";
/// A second session on the same door: its answer is what lifts the first session's notice.
const SECOND: &str = "s-notice-second";

#[test]
fn a_door_that_answers_in_one_session_lifts_the_notice_standing_in_another() {
    let root = letibot_sessionlog::testing::scratch("provider-answered");
    std::fs::create_dir_all(root.join("config/letibot")).expect("config dir");
    // SAFETY: this binary has ONE test, and these are set before the daemon, any thread that reads
    // config, or the harness exists.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::remove_var("DEEPSEEK_API_KEY");
        std::env::remove_var("GLM_API_KEY");
        std::env::remove_var("LETIBOT_MODE");
    }

    // A port with nothing behind it: the first session's round is refused there.
    let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = dead.local_addr().unwrap().port();
    drop(dead);
    std::fs::write(
        root.join("config/letibot/providers.toml"),
        format!(
            "# Written by crates/harnessd/tests/provider_answered_lifts_the_notice.rs.\n\
             [provider.selfy]\nprotocol = \"chat-completions\"\nkey = \"sk-not-used\"\n\
             model = \"m\"\nwindow = 32768\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
    .expect("providers.toml");

    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let mut cfg = Config::for_this_box(&workspace);
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.http_retries = 0;
    cfg.session_id = FIRST.into();
    cfg.vocab_gguf = None;
    cfg.provider = Some(ProviderConfig {
        name: "selfy".into(),
        model: Some("m".into()),
        api_key: None,
        thinking: false,
    });
    let parts: &'static Parts = Box::leak(Box::new(
        Parts::load(&cfg).expect("the byte vocabulary needs no model file"),
    ));

    let registry = Registry::new();
    registry
        .create(FIRST.to_string(), "", Sessions::wiring(&cfg))
        .expect("the daemon's own first session");
    registry
        .create(SECOND.to_string(), "", Sessions::wiring(&cfg))
        .expect("a second session on the same door");
    let mut sessions = Sessions::open_first(parts, cfg.clone(), registry.clone())
        .expect("the daemon opens its first session");
    let first = registry.get(FIRST).expect("the first session's hub");
    let second = registry.get(SECOND).expect("the second session's hub");

    let failed = sessions.submit_operator(FIRST, "say something");
    assert!(
        failed.is_err(),
        "nothing listens on the port, so the round cannot answer: {failed:?}"
    );
    let said = warnings(&first);
    assert!(
        said.iter().any(|s| s.starts_with("endpoint_refused:")),
        "the refusal was not filed as the standing notice: {said:?}"
    );

    // The door comes back: one server, on the port that refused a moment ago.
    let served = Fake::bind(port, "the door answers again");
    let reply = sessions
        .submit_operator(SECOND, "say something")
        .expect("the door answers the second session");
    assert!(
        reply.text.contains("the door answers again"),
        "the second session was answered: {reply:?}"
    );
    assert!(served.rounds() > 0, "the door was asked");

    let said = warnings(&first);
    let refused = said
        .iter()
        .position(|s| s.starts_with("endpoint_refused:"))
        .expect("the notice was standing");
    let lifted = said
        .iter()
        .position(|s| s.starts_with("provider_answered:"))
        .expect("the door that answered lifted the first session's notice");
    assert!(
        lifted > refused,
        "the lift is filed after the trouble it takes down: {said:?}"
    );
    assert!(
        !warnings(&second)
            .iter()
            .any(|s| s.starts_with("provider_answered:")),
        "a session that held no notice is told nothing: {:?}",
        warnings(&second)
    );
}

/// Every warning this hub published, as `code: detail`.
fn warnings(hub: &Arc<letibot_sessionlog::Hub>) -> Vec<String> {
    hub.retained()
        .into_iter()
        .filter_map(|env| match env.event {
            SessionEvent::Warning { code, detail, .. } => Some(format!("{code}: {detail}")),
            _ => None,
        })
        .collect()
}

/// A fake provider on the loopback port the first session found dead, answering one SSE round per
/// request and the daemon's probes as probes.
struct Fake {
    rounds: Arc<Mutex<usize>>,
}

impl Fake {
    fn bind(port: u16, text: &'static str) -> Fake {
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).expect("the port rebinds");
        let rounds = Arc::new(Mutex::new(0usize));
        let seen = Arc::clone(&rounds);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let (line, body) = read_request(conn.try_clone().expect("clone the socket"));
                if is_probe(&line, &body) {
                    let _ = answer_probe(conn);
                    continue;
                }
                *seen.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                let _ = write_sse(conn, text);
            }
        });
        Fake { rounds }
    }

    fn rounds(&self) -> usize {
        *self.rounds.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// One round as SSE, in the shapes the other harnessd fakes serve.
fn write_sse(mut stream: std::net::TcpStream, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut body = String::new();
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[{"delta":{"content": text}}]})
    ));
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
    ));
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[],"usage":{
            "prompt_tokens": 50,
            "completion_tokens": 9,
            "prompt_cache_hit_tokens": 20,
        }})
    ));
    body.push_str("data: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}
