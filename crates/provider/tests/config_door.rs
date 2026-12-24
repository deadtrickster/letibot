//! A door declared in providers.toml alone completes a tool-calling turn against a stub on
//! loopback: Kimi with its quirks as keys, and an Ollama endpoint with none.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use letibot_backend::{Finish, MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::openai::OpenAiProvider;
use letibot_provider::presets::Origin;
use letibot_transcript::{ToolCall, ToolOutcome, TranscriptItem, UserPart};
use serde_json::Value;

const CALL: &str = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"look first\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\
\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
data: [DONE]\n\n";

const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"it says hi\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
data: [DONE]\n\n";

/// A chat-completions server: a tool call to the first request, text to every later one.
/// Records each request's path and body.
/// Each request's path and body, in arrival order.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

fn stub(path: &str) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}{path}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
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
            reader.read_exact(&mut body).unwrap();
            let n = {
                let mut seen = recorded.lock().unwrap();
                let target = first.split_whitespace().nth(1).unwrap_or("").to_string();
                seen.push((target, serde_json::from_slice(&body).unwrap()));
                seen.len()
            };
            let answer = if n == 1 { CALL } else { ANSWER };
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (url, seen)
}

fn providers_toml(tag: &str, body: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("letibot-config-door-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("providers.toml");
    std::fs::write(&f, body).unwrap();
    f
}

/// The `level` field has an untyped enum, which is the schema Kimi refuses.
const TOOLS: &[&str] = &[
    r#"{"type":"function","function":{"name":"read","description":"read a file","parameters":{"type":"object","properties":{"path":{"type":"string"},"level":{"enum":["a","b"]}}}}}"#,
];

/// One tool-calling turn: the model calls `read`, the result goes back, the model answers.
fn turn(p: &OpenAiProvider) {
    let tools: Vec<String> = TOOLS.iter().map(|t| t.to_string()).collect();
    let mut items = vec![TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text {
            text: "read a.txt".into(),
        }],
    }];
    let called = p
        .complete(&req(&tools, &items), &mut |_| StreamFlow::Continue)
        .expect("the stub answers the first round");
    assert_eq!(called.finish, Finish::ToolCalls);
    assert_eq!(
        called.tool_calls,
        vec![ToolCall {
            id: "c1".into(),
            name: "read".into(),
            arguments: "{\"path\":\"a.txt\"}".into(),
        }]
    );
    items.push(TranscriptItem::Reasoning {
        text: called.reasoning.clone(),
        field: letibot_transcript::ReasoningField::ReasoningContent,
        truncated: false,
    });
    items.push(TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: called.tool_calls.clone(),
        truncated: false,
    });
    items.push(TranscriptItem::ToolResult {
        call_id: "c1".into(),
        name: "read".into(),
        outcome: ToolOutcome::Ok,
        payload: "hi".into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    });
    let answered = p
        .complete(&req(&tools, &items), &mut |_| StreamFlow::Continue)
        .expect("the stub answers the second round");
    assert_eq!(answered.text, "it says hi");
    assert_eq!(answered.finish, Finish::Stop);
}

fn req<'a>(tools: &'a [String], items: &'a [TranscriptItem]) -> TurnRequest<'a> {
    TurnRequest {
        system: "you read files",
        tools_json: tools,
        items,
        tail: &[],
        max_output_tokens: Some(512),
        thinking: None,
        json: false,
    }
}

#[test]
fn a_kimi_door_from_config_alone_completes_a_tool_turn_with_its_quirks_on_the_wire() {
    let (url, seen) = stub("/coding/v1/chat/completions");
    let f = providers_toml(
        "kimi",
        &format!(
            "[provider.mykimi]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\n\
             model = \"k3\"\nkey = \"sk-test\"\nthinking = \"thinking\"\n\
             effort_field = \"reasoning_effort\"\neffort_levels = [\"off\", \"low\", \"high\", \"max\"]\n\
             reasoning_echo = \"always\"\nreasoning_required = true\n\
             tool_schema = \"typed-enum\"\ncache_key = true\n\
             fixed = [\"temperature\"]\n"
        ),
    );
    let door = letibot_provider::registry::lookup("mykimi", Some(&f)).unwrap();
    assert_eq!(door.origin, Origin::Config);
    let creds = letibot_provider::keys::resolve(door, None, Some(&f)).unwrap();
    let p = OpenAiProvider::new(door, None, creds).with_effort(Some("medium"));
    assert!(
        p.effort_notice()
            .is_some_and(|n| n.contains("`medium` is sent as `high`")),
        "{:?}",
        p.effort_notice()
    );
    turn(&p);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (path, body) in seen.iter() {
        assert_eq!(path, "/coding/v1/chat/completions");
        assert_eq!(body["model"], "k3");
        assert_eq!(body["thinking"], serde_json::json!({"type": "enabled"}));
        assert_eq!(body["reasoning_effort"], "high");
        assert!(body["prompt_cache_key"].is_string(), "{body}");
        let level = &body["tools"][0]["function"]["parameters"]["properties"]["level"];
        assert_eq!(level["type"], "string", "{body}");
    }
    let second = &seen[1].1["messages"];
    let call = second
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["tool_calls"].is_array())
        .expect("the assistant's call went back");
    assert_eq!(call["reasoning_content"], "look first");
}

#[test]
fn an_ollama_door_from_config_alone_completes_a_tool_turn_with_a_plain_body() {
    let (url, seen) = stub("/v1/chat/completions");
    let f = providers_toml(
        "ollama",
        &format!(
            "[provider.ollama]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\n\
             model = \"qwen3-coder\"\nkey = \"ollama\"\nwindow = 32768\n\
             max_tokens_field = \"max_completion_tokens\"\n"
        ),
    );
    let door = letibot_provider::registry::lookup("ollama", Some(&f)).unwrap();
    let creds = letibot_provider::keys::resolve(door, None, Some(&f)).unwrap();
    let p = OpenAiProvider::new(door, None, creds).with_effort(Some("high"));
    assert!(
        p.effort_notice()
            .is_some_and(|n| n.contains("no effort switch")),
        "{:?}",
        p.effort_notice()
    );
    turn(&p);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (path, body) in seen.iter() {
        assert_eq!(path, "/v1/chat/completions");
        assert_eq!(body["model"], "qwen3-coder");
        assert_eq!(body["max_completion_tokens"], 512);
        for absent in [
            "max_tokens",
            "thinking",
            "reasoning_effort",
            "prompt_cache_key",
            "response_format",
        ] {
            assert!(body.get(absent).is_none(), "{absent} in {body}");
        }
        let level = &body["tools"][0]["function"]["parameters"]["properties"]["level"];
        assert!(level.get("type").is_none(), "plain schemas: {body}");
    }
}

/// A server that answers every request with a 403 and records each request's `User-Agent`.
fn gate() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/coding/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let agents = Arc::new(Mutex::new(Vec::new()));
    let recorded = agents.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut length = 0usize;
            let mut agent = String::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                let lower = h.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
                if lower.starts_with("user-agent:") {
                    agent = h["user-agent:".len()..].trim().to_string();
                }
            }
            let mut body = vec![0u8; length];
            let _ = reader.read_exact(&mut body);
            recorded.lock().unwrap().push(agent);
            let denied = r#"{"error":{"message":"denied"}}"#;
            let _ = write!(
                conn,
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{denied}",
                denied.len()
            );
        }
    });
    (url, agents)
}

#[test]
fn a_kimi_door_from_config_alone_names_itself_explains_a_403_and_keeps_k3_1_thinking() {
    let (url, agents) = gate();
    let entry = |extra: &str| {
        format!(
            "[provider.mykimi]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\n\
             model = \"k3.1-pro\"\nkey = \"sk-test\"\nthinking = \"thinking\"\n{extra}"
        )
    };
    let f = providers_toml(
        "kimi-gate",
        &entry("client_gate = true\nthinking_locked = [\"3.1\"]\n"),
    );
    let door = letibot_provider::registry::lookup("mykimi", Some(&f)).unwrap();
    let creds = letibot_provider::keys::resolve(door, None, Some(&f)).unwrap();
    let p = OpenAiProvider::new(door, None, creds.clone());
    let items = vec![TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: "hi".into() }],
    }];
    let off = TurnRequest {
        thinking: Some(false),
        ..req(&[], &items)
    };
    let body = p.body(&off).unwrap();
    assert!(
        body.get("thinking").is_none(),
        "K3.1 is never sent disabled: {body}"
    );
    let k3 = OpenAiProvider::new(door, Some("k3"), creds);
    assert_eq!(
        k3.body(&off).unwrap()["thinking"],
        serde_json::json!({"type": "disabled"})
    );

    let Err(letibot_backend::BackendError::Refused { status, body, .. }) =
        p.complete(&req(&[], &items), &mut |_| StreamFlow::Continue)
    else {
        panic!("a 403 is a refusal");
    };
    assert_eq!(status, 403);
    assert!(body.contains("User-Agent"), "{body}");
    assert!(agents.lock().unwrap()[0].starts_with("letibot/"));

    // Without the keys the same entry is a plain door: no gate sentence, `disabled` is sent.
    let f = providers_toml("kimi-plain", &entry(""));
    let door = letibot_provider::registry::lookup("mykimi", Some(&f)).unwrap();
    let creds = letibot_provider::keys::resolve(door, None, Some(&f)).unwrap();
    let p = OpenAiProvider::new(door, None, creds);
    assert_eq!(
        p.body(&off).unwrap()["thinking"],
        serde_json::json!({"type": "disabled"})
    );
    let Err(letibot_backend::BackendError::Refused { body, .. }) =
        p.complete(&req(&[], &items), &mut |_| StreamFlow::Continue)
    else {
        panic!("a 403 is a refusal");
    };
    assert!(!body.contains("User-Agent"), "{body}");
}

/// A door whose template prints the effort level in its own system block (R424): the level is a
/// per-request budget the server applies after rendering, so the prompt-relevant body is identical
/// at every level, no level word and no template kwarg go out, and thinking off is a budget of 0.
#[test]
fn effort_on_a_budget_door_is_a_number_and_leaves_the_prompt_alone() {
    let f = providers_toml(
        "budget",
        "[provider.q4]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"qwen4-35b-a3b\"\n\
         key = \"none\"\nhosting = \"self\"\neffort = \"budget\"\n",
    );
    let items = vec![TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text {
            text: "what is 2 + 2".into(),
        }],
    }];
    let door = letibot_provider::registry::lookup("q4", Some(&f)).unwrap();
    let creds = letibot_provider::keys::resolve(door, None, Some(&f)).unwrap();
    let body = |level: Option<&str>, thinking: Option<bool>| {
        OpenAiProvider::new(door, None, creds.clone())
            .with_self_hosted(true)
            .with_effort(level)
            .body(&TurnRequest {
                thinking,
                ..req(&[], &items)
            })
            .unwrap()
    };
    assert_eq!(body(Some("off"), None)["reasoning_budget_tokens"], 0);
    assert_eq!(body(Some("low"), None)["reasoning_budget_tokens"], 1024);
    assert_eq!(
        body(Some("medium"), None)["reasoning_budget_tokens"],
        4096,
        "{}",
        body(Some("medium"), None)
    );
    for level in ["high", "max"] {
        assert!(
            body(Some(level), None)
                .get("reasoning_budget_tokens")
                .is_none(),
            "{level} takes the door's own uncapped head: {}",
            body(Some(level), None)
        );
    }
    // The budget is the only thing that moves, and it is a number the template never sees: strip it
    // and every level's body is the same bytes, which is the whole point - `/effort` is free.
    let mut one: Option<Value> = None;
    for level in ["off", "low", "medium", "high", "max"] {
        let mut b = body(Some(level), None);
        assert!(b.get("chat_template_kwargs").is_none(), "{level}: {b}");
        assert!(b.get("reasoning_effort").is_none(), "{level}: {b}");
        assert!(b.get("thinking").is_none(), "{level}: {b}");
        b.as_object_mut().unwrap().remove("reasoning_budget_tokens");
        match &one {
            None => one = Some(b),
            Some(same) => assert_eq!(same, &b, "{level} changed the prompt"),
        }
    }
    // A turn asked not to think spends 0 at any level, and nothing template-visible changes: the
    // cheap wake of 9936c03cb stays allowed here, and a fold keeps the conversation's prefix.
    let off = body(Some("high"), Some(false));
    assert_eq!(off["reasoning_budget_tokens"], 0, "{off}");
    assert!(off.get("chat_template_kwargs").is_none(), "{off}");
    use letibot_backend::MessagesBackend;
    assert!(
        !OpenAiProvider::new(door, None, creds.clone()).thinking_off_reshapes_the_prompt(),
        "a budget door's word for not thinking is a number, not a kwarg"
    );

    // The table is the operator's: named rungs move, the rest keep the defaults, `none` sends
    // nothing, and a pinned level goes out with every request - constant, so it never re-prefills.
    let pinned = providers_toml(
        "budget-pinned",
        "[provider.q4]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"qwen4-35b-a3b\"\n\
         key = \"none\"\nhosting = \"self\"\neffort_field = \"reasoning_effort\"\n\
         effort_budget = [\"low=256\", \"medium=2048\", \"high=65536\"]\n\
         effort_pinned = \"high\"\n",
    );
    let door = letibot_provider::registry::lookup("q4", Some(&pinned)).unwrap();
    let creds = letibot_provider::keys::resolve(door, None, Some(&pinned)).unwrap();
    let body = |level: &str| {
        OpenAiProvider::new(door, None, creds.clone())
            .with_effort(Some(level))
            .body(&req(&[], &items))
            .unwrap()
    };
    assert_eq!(body("off")["reasoning_budget_tokens"], 0);
    assert_eq!(body("low")["reasoning_budget_tokens"], 256);
    assert_eq!(body("high")["reasoning_budget_tokens"], 65536);
    assert!(
        body("max").get("reasoning_budget_tokens").is_none(),
        "{}",
        body("max")
    );
    for level in ["off", "low", "medium", "high", "max"] {
        assert_eq!(
            body(level)["reasoning_effort"],
            "high",
            "the pin, never the session's level"
        );
    }

    // And a door that never said `effort = "budget"` is byte-for-byte what it was: the level word,
    // the template kwarg for a fold, and no budget field anywhere.
    let word = providers_toml(
        "budget-untouched",
        "[provider.q4]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"qwen4-35b-a3b\"\n\
         key = \"none\"\nhosting = \"self\"\neffort_field = \"reasoning_effort\"\n",
    );
    let door = letibot_provider::registry::lookup("q4", Some(&word)).unwrap();
    let creds = letibot_provider::keys::resolve(door, None, Some(&word)).unwrap();
    let on = OpenAiProvider::new(door, None, creds.clone())
        .with_effort(Some("low"))
        .body(&req(&[], &items))
        .unwrap();
    assert_eq!(on["reasoning_effort"], "low", "{on}");
    assert!(on.get("reasoning_budget_tokens").is_none(), "{on}");
    let fold = OpenAiProvider::new(door, None, creds)
        .with_self_hosted(true)
        .body(&TurnRequest {
            thinking: Some(false),
            ..req(&[], &items)
        })
        .unwrap();
    assert_eq!(
        fold["chat_template_kwargs"],
        serde_json::json!({"enable_thinking": false}),
        "{fold}"
    );
    assert!(fold.get("reasoning_budget_tokens").is_none(), "{fold}");
}

/// The summary turn is the one turn that must not think, and every door reads its own word for that.
/// One word for every door is how a fold kept thinking on a server that ignores the vendor's
/// object: this is the body a summary turn sends on each door kind.
#[test]
fn a_summary_turn_is_told_not_to_think_in_the_word_its_own_door_reads() {
    let items = vec![TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text {
            text: "the whole conversation".into(),
        }],
    }];
    // What a summary turn sends: reasoning off, and the one cap the record and the thinking share.
    let summary = TurnRequest {
        thinking: Some(false),
        max_output_tokens: Some(20_000),
        ..req(&[], &items)
    };
    let empty = providers_toml("summary-empty", "");
    let body = |name: &str, file: &std::path::Path, model: Option<&str>| {
        let door = letibot_provider::registry::lookup(name, Some(file)).unwrap();
        let creds = letibot_provider::keys::resolve(door, Some("sk-test"), Some(file)).unwrap();
        OpenAiProvider::new(door, model, creds)
            // What `build_provider` sets from the file: the one fact that is not in the preset.
            .with_self_hosted(letibot_provider::registry::self_hosted(name, Some(file)))
            .body(&summary)
            .unwrap()
    };

    // A vendor door: the object its own API reads, and no template kwargs anywhere near it.
    let vendor = body("deepseek", &empty, None);
    assert_eq!(vendor["thinking"], serde_json::json!({"type": "disabled"}));
    assert!(vendor.get("chat_template_kwargs").is_none(), "{vendor}");
    assert_eq!(vendor["max_tokens"], 20_000, "the very cap it was given");
    let on = TurnRequest {
        thinking: Some(true),
        ..req(&[], &items)
    };
    let door = letibot_provider::registry::lookup("deepseek", Some(&empty)).unwrap();
    let creds = letibot_provider::keys::resolve(door, Some("sk-test"), Some(&empty)).unwrap();
    assert_eq!(
        OpenAiProvider::new(door, None, creds).body(&on).unwrap()["thinking"],
        serde_json::json!({"type": "enabled"}),
        "and a turn that thinks still asks for it"
    );

    // A door the operator hosts, with no vendor field: a server rendering the model's own template,
    // so the template's kwarg is the switch it reads. This is the darwin door's shape.
    let llama = providers_toml(
        "summary-llama",
        "[provider.darwin]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"darwin-180b\"\n\
         key = \"none\"\nhosting = \"self\"\nwindow = 262144\n",
    );
    let darwin = body("darwin", &llama, None);
    assert_eq!(
        darwin["chat_template_kwargs"],
        serde_json::json!({"enable_thinking": false}),
        "{darwin}"
    );
    assert!(darwin.get("thinking").is_none(), "{darwin}");
    // And it says so: that kwarg is rendered by the template, so a fold keeps the turn's thinking.
    let reshapes = |name: &str, file: &std::path::Path| {
        use letibot_backend::MessagesBackend;
        let door = letibot_provider::registry::lookup(name, Some(file)).unwrap();
        let creds = letibot_provider::keys::resolve(door, Some("sk-test"), Some(file)).unwrap();
        OpenAiProvider::new(door, None, creds).thinking_off_reshapes_the_prompt()
    };
    assert!(reshapes("darwin", &llama));
    assert!(
        !reshapes("deepseek", &empty),
        "a vendor's object reshapes nothing"
    );

    // The same door naming the kwarg its own template reads.
    let other = providers_toml(
        "summary-other-kwarg",
        "[provider.darwin]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"darwin-180b\"\n\
         key = \"none\"\nhosting = \"self\"\n\
         thinking_off = \"chat_template_kwargs.thinking_mode\"\n",
    );
    assert_eq!(
        body("darwin", &other, None)["chat_template_kwargs"],
        serde_json::json!({"thinking_mode": false}),
        "the door's own word, not this build's"
    );

    // A door with no switch says nothing at all, wherever it is.
    let plain = providers_toml(
        "summary-plain",
        "[provider.proxy]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"m\"\nkey = \"k\"\n",
    );
    let metered = body("proxy", &plain, None);
    assert!(metered.get("chat_template_kwargs").is_none(), "{metered}");
    assert!(metered.get("thinking").is_none(), "{metered}");
    let off = providers_toml(
        "summary-no-switch",
        "[provider.darwin]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"darwin-180b\"\n\
         key = \"none\"\nhosting = \"self\"\nthinking_off = \"none\"\n",
    );
    let silent = body("darwin", &off, None);
    assert!(silent.get("chat_template_kwargs").is_none(), "{silent}");
    assert!(silent.get("thinking").is_none(), "{silent}");
}
