//! R673: `/login chat` and `/logout chat` against a stub head API on loopback: the daemon finds
//! the server through `head-api.json`, asks its operator routes with the operator secret, and
//! answers the operator's line. The operator-only rule and the busy-turn gate are here too.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use super::*;
use crate::harness::login_chat::set_state_override;
use crate::nag_pause::NagBy;
use crate::slash::{LoginChatVerb, Slash};

static ENV: Mutex<()> = Mutex::new(());

type Responder = Arc<dyn Fn(&str, &str) -> (u16, String) + Send + Sync>;

/// One request the stub saw: `(method, path, authorization, body)`.
type Call = (String, String, String, String);
type Seen = Arc<Mutex<Vec<Call>>>;

struct Stub {
    addr: SocketAddr,
    seen: Seen,
}

impl Stub {
    fn start(responder: Responder) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let seen = seen2.clone();
                let responder = responder.clone();
                std::thread::spawn(move || serve_one(stream, seen, responder));
            }
        });
        Stub { addr, seen }
    }

    fn calls(&self) -> Vec<Call> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve_one(stream: TcpStream, seen: Seen, responder: Responder) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut len = 0usize;
    let mut auth = String::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 {
            break;
        }
        let h = h.trim();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            if k == "content-length" {
                len = v.trim().parse().unwrap_or(0);
            }
            if k == "authorization" {
                auth = v.trim().to_string();
            }
        }
    }
    let mut body = vec![0u8; len];
    if len > 0 {
        let _ = reader.read_exact(&mut body);
    }
    let body = String::from_utf8_lossy(&body).to_string();
    seen.lock()
        .unwrap()
        .push((method.clone(), path.clone(), auth, body));
    let (status, answer) = responder(&method, &path);
    let mut out = stream;
    let _ = write!(
        out,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{answer}",
        answer.len()
    );
    let _ = out.flush();
}

fn ok_routes() -> Responder {
    Arc::new(|_method, path| {
        match path {
        "/v1/operator/links" => (
            200,
            r#"{"links":[{"label":"librechat:alex","created":"2026-12-21"},{"label":"alice","created":null}]}"#
                .into(),
        ),
        "/v1/operator/pair/lookup" => (
            200,
            r#"{"code":"K7Q-4FX","client":"librechat","account_hint":"alex","expires_in":271,"state":"pending"}"#
                .into(),
        ),
        "/v1/operator/pair/approve" => {
            (200, r#"{"label":"librechat:alex","created":"2026-12-21"}"#.into())
        }
        "/v1/operator/pair/deny" => (200, r#"{"state":"denied"}"#.into()),
        "/v1/operator/revoke" => {
            (200, r#"{"revoked":1,"labels":["librechat:alex"],"denied":1}"#.into())
        }
        _ => (404, r#"{"error":{"message":"no route"}}"#.into()),
    }
    })
}

fn a_session(tag: &str) -> Harness {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("login-chat-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let id = format!("s-login-{tag}");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.vocab_gguf = None;
    cfg.session_id = id.clone();
    cfg.store = Some(dir.join("sessions.db"));
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    Harness::open(&parts, cfg, Hub::new(&id)).expect("the session opens")
}

/// Point the verb at a state file naming `addr` and the operator secret. The lock serialises the
/// tests in this file, since the override is process-global.
struct State {
    _env: std::sync::MutexGuard<'static, ()>,
}

impl State {
    fn at(addr: SocketAddr, secret: &str) -> State {
        let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "head-api-state-{}-{}.json",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
        ));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = format!(
            r#"{{"listen":"{}","token_file":"/nowhere/head-api.tokens","operator_secret":"{secret}","pid":1}}"#,
            addr
        );
        std::fs::write(&path, body).unwrap();
        set_state_override(Some(path));
        State { _env: env }
    }

    fn missing() -> State {
        let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("head-api-missing-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        set_state_override(Some(path));
        State { _env: env }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        set_state_override(None);
    }
}

#[test]
fn slash_parses_login_chat_and_logout_chat() {
    assert_eq!(
        Slash::parse("login chat"),
        Slash::LoginChat(LoginChatVerb::List)
    );
    assert_eq!(
        Slash::parse("login chat k7q-4fx"),
        Slash::LoginChat(LoginChatVerb::Approve {
            code: "k7q-4fx".into()
        })
    );
    assert_eq!(
        Slash::parse("login chat deny K7Q-4FX"),
        Slash::LoginChat(LoginChatVerb::Deny {
            code: "K7Q-4FX".into()
        })
    );
    assert!(matches!(Slash::parse("login chat a b"), Slash::Help(_)));
    assert_eq!(
        Slash::parse("logout chat librechat:alex"),
        Slash::LogoutChat {
            label: "librechat:alex".into()
        }
    );
    assert!(matches!(Slash::parse("logout chat"), Slash::Help(_)));
    assert!(matches!(Slash::parse("logout"), Slash::Help(_)));
    assert!(matches!(Slash::parse("login"), Slash::Help(_)));
    // The gate takes both while a turn runs, so the busy path must answer them.
    assert!(Harness::handles_slash_while_busy("login chat K7Q-4FX"));
    assert!(Harness::handles_slash_while_busy(
        "logout chat librechat:alex"
    ));
}

#[test]
fn approving_a_code_asks_lookup_then_approve_with_the_operator_secret() {
    let stub = Stub::start(ok_routes());
    let _state = State::at(stub.addr, "ops-secret");
    let mut h = a_session("approve");
    let reply = h.login_chat_verb(
        LoginChatVerb::Approve {
            code: "K7Q-4FX".into(),
        },
        NagBy::Operator,
    );
    assert!(reply.ok, "{:?}", reply.lines);
    let said = reply.lines.join(" ");
    assert!(said.contains("linked LibreChat account alex"), "{said}");
    assert!(said.contains("librechat:alex"), "{said}");
    assert!(said.contains("since 2026-12-21"), "{said}");
    assert!(
        said.contains("/remote-control"),
        "the answer says what a link can reach: {said}"
    );

    let calls = stub.calls();
    let paths: Vec<&str> = calls.iter().map(|c| c.1.as_str()).collect();
    assert_eq!(
        paths,
        vec!["/v1/operator/pair/lookup", "/v1/operator/pair/approve"],
        "the lookup comes first and the approve second"
    );
    for (method, path, auth, body) in &calls {
        assert_eq!(method, "POST");
        assert_eq!(auth, "Bearer ops-secret", "{path}");
        assert!(body.contains("K7Q-4FX"), "{path}: {body}");
    }
}

#[test]
fn a_code_that_is_no_longer_pending_is_refused_before_approving() {
    let stub = Stub::start(Arc::new(|_m, path| {
        match path {
        "/v1/operator/pair/lookup" => (
            200,
            r#"{"code":"K7Q-4FX","client":"librechat","account_hint":null,"expires_in":0,"state":"expired"}"#
                .into(),
        ),
        _ => (404, r#"{"error":{"message":"unexpected"}}"#.into()),
    }
    }));
    let _state = State::at(stub.addr, "ops-secret");
    let mut h = a_session("expired");
    let reply = h.login_chat_verb(
        LoginChatVerb::Approve {
            code: "K7Q-4FX".into(),
        },
        NagBy::Operator,
    );
    assert!(!reply.ok);
    let said = reply.lines.join(" ");
    assert!(said.contains("is expired"), "{said}");
    let calls = stub.calls();
    assert_eq!(
        calls.len(),
        1,
        "no approve is sent for an expired code: {calls:?}"
    );
}

#[test]
fn deny_list_and_logout_name_what_they_did() {
    let stub = Stub::start(ok_routes());
    let _state = State::at(stub.addr, "ops-secret");
    let mut h = a_session("verb");

    let denied = h.login_chat_verb(
        LoginChatVerb::Deny {
            code: "K7Q-4FX".into(),
        },
        NagBy::Operator,
    );
    assert!(denied.ok, "{:?}", denied.lines);
    assert!(
        denied
            .lines
            .join(" ")
            .contains("declined pairing code `K7Q-4FX`")
    );

    let list = h.login_chat_verb(LoginChatVerb::List, NagBy::Operator);
    assert!(list.ok, "{:?}", list.lines);
    let said = list.lines.join("\n");
    assert!(said.contains("librechat:alex"), "{said}");
    assert!(said.contains("since 2026-12-21"), "{said}");
    assert!(said.contains("alice"), "{said}");

    let out = h.logout_chat_verb("librechat:alex", NagBy::Operator);
    assert!(out.ok, "{:?}", out.lines);
    let said = out.lines.join(" ");
    assert!(said.contains("revoked librechat:alex"), "{said}");
    assert!(said.contains("at once"), "{said}");
    assert!(said.contains("waiting pairing"), "{said}");

    let calls = stub.calls();
    let paths: Vec<&str> = calls.iter().map(|c| c.1.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "/v1/operator/pair/deny",
            "/v1/operator/links",
            "/v1/operator/revoke"
        ]
    );
    assert!(calls[2].3.contains("librechat:alex"), "{}", calls[2].3);
    assert!(calls.iter().all(|c| c.2 == "Bearer ops-secret"));
}

#[test]
fn revoking_a_label_that_is_not_there_says_so() {
    let stub = Stub::start(Arc::new(|_m, path| match path {
        "/v1/operator/revoke" => (200, r#"{"revoked":0,"labels":[],"denied":0}"#.into()),
        _ => (404, r#"{"error":{"message":"no route"}}"#.into()),
    }));
    let _state = State::at(stub.addr, "ops-secret");
    let mut h = a_session("revoke-miss");
    let reply = h.logout_chat_verb("nobody", NagBy::Operator);
    assert!(!reply.ok);
    let said = reply.lines.join(" ");
    assert!(said.contains("no token is labelled `nobody`"), "{said}");
}

#[test]
fn only_the_operator_links_or_revokes_and_a_missing_server_says_so() {
    let stub = Stub::start(ok_routes());
    let _state = State::at(stub.addr, "ops-secret");
    let mut h = a_session("operator");
    let refused = h.login_chat_verb(
        LoginChatVerb::Approve {
            code: "K7Q-4FX".into(),
        },
        NagBy::Model,
    );
    assert!(!refused.ok);
    assert!(refused.lines.join(" ").contains("the operator's verb"));
    let refused = h.logout_chat_verb("librechat:alex", NagBy::Model);
    assert!(!refused.ok);
    assert!(refused.lines.join(" ").contains("the operator's verb"));
    assert!(
        stub.calls().is_empty(),
        "a model's line must not reach the head API: {:?}",
        stub.calls()
    );

    drop(_state);
    let _missing = State::missing();
    let reply = h.login_chat_verb(LoginChatVerb::List, NagBy::Operator);
    assert!(!reply.ok);
    let said = reply.lines.join(" ");
    assert!(said.contains("no head-api is running"), "{said}");
    assert!(said.contains("docs/remote-control.md"), "{said}");
}
