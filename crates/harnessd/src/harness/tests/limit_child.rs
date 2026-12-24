//! A child's own row carries the park and the model it was moved to. `children.rs` restores both
//! when it opens the child, which is the door a reopened child and a fresh spawn both take.

use super::*;

/// The fixture's own doors: two loopback stubs the test points at below, so no operator key or
/// host is read and no dollar is spent. What the session opens with is this file, not the box's.
const OWN_PROVIDERS: &str = "# The fixture's own providers.toml. Nothing here is the operator's file.\n\
[glm]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nwindow = 131072\n\n\
[deepseek]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nwindow = 131072\n";

/// A child opened a second time comes back parked on the model whose limit it was waiting for,
/// rather than unlimited and re-spending the refusal.
#[test]
fn a_childs_open_puts_back_the_park_and_the_model_its_row_holds() {
    let own = OwnBox::new("child-park", OWN_PROVIDERS);
    let path = own.workspace().join("sessions.db");
    let open = |id: &str| {
        let mut cfg = Config::for_this_box(own.workspace());
        cfg.dialect = crate::Dialect::Qwen;
        cfg.store = Some(path.clone());
        cfg.session_id = id.into();
        cfg.parent_session_id = Some("s-parent".into());
        cfg.web_search = None;
        cfg.notes_home = Some(own.notes().to_path_buf());
        cfg.providers_file = Some(own.providers().to_path_buf());
        at_always_ask(&mut cfg);
        let parts = Parts::load(&cfg).expect("the tokeniser loads");
        Harness::open_with(
            &parts,
            cfg,
            Hub::new(id),
            Some(Box::new(letibot_tools::adjudicate::NoAdjudicator)),
            None,
        )
        .expect("the session opens")
    };

    let first = open("s-kid");
    assert!(first.store.is_some(), "the fixture has a store");
    drop(first);
    let store = letibot_tokencore::Store::open(&path).expect("the store opens");
    let until = letibot_sessionlog::event::now_ms() + 600_000;
    store
        .set_provider_choice("s-kid", Some("deepseek/deepseek-flash"))
        .unwrap();
    store
        .set_limit_state(
            "s-kid",
            Some(&format!(
                r#"{{"park":{{"until_ms":{until},"reset_ms":{until},"model":"glm","said":"usage limit reached"}}}}"#
            )),
        )
        .unwrap();
    drop(store);

    let mut again = open("s-kid");
    // The two calls `children.rs` makes at the child's open, in its order. The model half needs a
    // `providers.toml` naming `deepseek`, so what is pinned here is the park; the choice is read by
    // the same door a session's own resume uses.
    again.restore_provider_choice();
    again.restore_limit_state();

    let park = again.limit_park.clone().expect("the park came back");
    assert_eq!(park.model, "glm");
    assert_eq!(park.until_ms, until);
    let said: Vec<String> = again
        .hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } if code == "limit_park_restored" => {
                Some(detail.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("glm"), "{said:?}");
}

/// A model that is still limited but that no limit moved the session off says nothing on the row:
/// the operator's own switch is not "on X until then". A move the limit made still says so.
#[test]
fn only_a_move_a_limit_made_puts_the_old_model_on_the_row() {
    let own = OwnBox::new("moved-row", OWN_PROVIDERS);
    let path = own.workspace().join("sessions.db");
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(path);
    cfg.session_id = "s-moved".into();
    cfg.parent_session_id = Some("s-parent".into());
    cfg.web_search = None;
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the tokeniser loads");
    let mut h = Harness::open_with(
        &parts,
        cfg,
        Hub::new("s-moved"),
        Some(Box::new(letibot_tools::adjudicate::NoAdjudicator)),
        None,
    )
    .expect("the session opens");
    let until = letibot_sessionlog::event::now_ms() + 3 * 86_400_000;
    h.limited.insert("glm-coding/glm-5.4".into(), until);
    assert_eq!(
        h.limit_row_while_moved(),
        None,
        "nothing moved this session"
    );

    h.limit_return = Some(crate::harness::limit::LimitReturn {
        model: "glm-coding/glm-5.4".into(),
        at_ms: until,
        owed: None,
        picked: None,
    });
    let row = h.limit_row_while_moved().expect("a limit moved it");
    assert!(
        row.starts_with("glm-coding/glm-5.4 reset ") && row.contains("is past wait_if_within"),
        "{row}"
    );
}

/// One loopback provider stub: drain a request and answer with `head`+`body`, or skip a
/// body-less GET probe. Returns its port and the number of real rounds it took.
fn loopback_stub(head: &str, body: &str) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let head = head.to_string();
    let body = body.to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut acc: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            let mut head_end = None;
            let mut want = 0usize;
            loop {
                match s.read(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Ok(0) | Err(_) => break,
                    Ok(n) => acc.extend_from_slice(&buf[..n]),
                }
                if head_end.is_none()
                    && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    head_end = Some(at);
                    want = acc[..at]
                        .split(|b| *b == b'\n')
                        .find_map(|line| {
                            let line = String::from_utf8_lossy(line);
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                }
                if let Some(at) = head_end
                    && acc.len() - (at + 4) >= want
                {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&acc);
            let line = text.lines().next().unwrap_or("").trim().to_string();
            let body_len = head_end
                .map(|at| acc.len().saturating_sub(at + 4))
                .unwrap_or(0);
            if body_len == 0 && line.starts_with("GET ") && !line.starts_with("GET /props ") {
                let _ = s.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = s.flush();
                continue;
            }
            seen.fetch_add(1, Ordering::SeqCst);
            let _ = write!(s, "{head}{body}");
            let _ = s.flush();
        }
    });
    (port, hits)
}

/// A reviewer is spawned as the gatekeeper seat: even with the project's `on_limit = "wait"`,
/// the child follows its fallback on a 429 and finishes with an answer.
#[test]
fn a_child_that_asks_for_limit_switch_follows_the_fallback_and_answers() {
    use letibot_tools::builtins::task::{Placement, TaskRunner as _, TaskSpec, TaskStatus};
    use std::sync::atomic::Ordering;
    // The gatekeeper seat is seated on a confined execution backend, which needs a cgroup tree.
    let Some(_) = letibot_tokencore::apparatus::present(
        "a process-lifetime tree (cgroup v2; process groups on macOS)",
        letibot_tools::host_tree().is_ok(),
    ) else {
        return;
    };
    let limit = "Weekly/Monthly Limit Exhausted. Your limit will reset at 2030-01-01 \
                 00:00:00. (1310)";
    let refuse = format!("{{\"error\":{{\"message\":\"{limit}\",\"code\":\"1310\"}}}}");
    let (glm_port, glm_hits) = loopback_stub(
        &format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            refuse.len()
        ),
        &refuse,
    );
    let answer = "data: {\"choices\":[{\"delta\":{\"content\":\"STUB_ANSWER\"}}]}\n\n\
                  data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                  data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":4}}\n\n\
                  data: [DONE]\n\n";
    let (ds_port, ds_hits) = loopback_stub(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        answer,
    );
    let own = OwnBox::new(
        "child-switch",
        &format!(
            "[glm]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{glm_port}/v1/chat/completions\"\nwindow = 131072\n\n\
             [deepseek]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{ds_port}/v1/chat/completions\"\nwindow = 131072\n"
        ),
    );
    let mut base = Config::for_this_box(own.workspace());
    at_always_ask(&mut base);
    base.session_id = "s-gatekeeper".into();
    base.notes_home = Some(own.notes().to_path_buf());
    base.providers_file = Some(own.providers().to_path_buf());
    base.on_limit = crate::leticode_config::OnLimit::Wait;
    base.wait_if_within = std::time::Duration::from_secs(45 * 60);
    base.fallback = vec!["deepseek/deepseek-flash".into()];
    base.fallback_for = Default::default();
    base.http_retries = 0;
    base.endpoint_waits = Vec::new();
    base.limit_probe = Vec::new();
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create_under("s-gatekeeper", "the parent", Default::default(), None)
        .expect("the parent's hub");
    let runner = crate::harness::children::HarnessTaskRunner::for_enqueue(
        &parts,
        base,
        registry,
        Vec::new(),
    );
    *runner.local_window.lock().unwrap() = Some(Some(32_768));
    let spec = TaskSpec {
        role: "gatekeeper".into(),
        placement: Placement::Host,
        placement_asked: true,
        model: Some("glm/glm-5.3".into()),
        ..TaskSpec::default()
    };
    let handle = runner
        .start("review this change", &spec)
        .expect("the child starts");
    let slot = runner
        .slots
        .lock()
        .unwrap()
        .iter()
        .find(|(h, _)| h == &handle)
        .map(|(_, s)| s.clone())
        .expect("a slot for the child");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let settled = loop {
        if let Some(status) = slot.settled_status() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the child did not finish after switching: {:?}",
            slot.status()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    match settled {
        TaskStatus::Done { answer, .. } => {
            assert!(
                answer.contains("STUB_ANSWER"),
                "the fallback answered: {answer}"
            )
        }
        other => panic!("expected an answer from the fallback, got {other:?}"),
    }
    assert_eq!(
        glm_hits.load(Ordering::SeqCst),
        1,
        "the limited model was asked once"
    );
    assert!(
        ds_hits.load(Ordering::SeqCst) >= 1,
        "the fallback door took the round"
    );
}
