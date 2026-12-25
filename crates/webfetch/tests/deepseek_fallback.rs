//! The curl -> DeepSeek fallback chain against two local stand-ins. Never the real API: the
//! DeepSeek endpoint is passed outright, and the provider key reader is given a temp file.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_tools::builtins::external::scripted;
use letibot_tools::testing::{Harness, writable_external_harness};
use letibot_tools::{ExternalBackends, ToolResult};
use letibot_transcript::ToolOutcome;
use letibot_webfetch::{CurlFetcher, DeepSeekFetcher, WebFetchPolicy, attach_with, compose};

struct Stub {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Stub {
    fn new(responses: Vec<(u16, &'static str, String)>) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let thread = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                let Ok((mut sock, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(n) = sock.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..at]).to_lowercase();
                        let want = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= at + 4 + want {
                            break;
                        }
                    }
                }
                seen2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let (status, content_type, body) = queue.lock().unwrap().pop_front().unwrap_or((
                    200,
                    "application/json",
                    "{}".to_string(),
                ));
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes());
                let _ = sock.flush();
            }
        });
        Stub {
            base,
            seen,
            stop,
            thread: Some(thread),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn http(status: u16, content_type: &'static str, body: &str) -> (u16, &'static str, String) {
    (status, content_type, body.to_string())
}

fn deepseek_ok(content: &str) -> (u16, &'static str, String) {
    (
        200,
        "application/json",
        serde_json::json!({"title": "Example", "content": content}).to_string(),
    )
}

fn deepseek_404() -> (u16, &'static str, String) {
    (
        404,
        "application/json",
        r#"{"error":{"message":"No usable content found for this URL","type":"invalid_request_error","param":null,"code":"no_content"}}"#
            .to_string(),
    )
}

fn stub_deepseek(stub: &Stub) -> DeepSeekFetcher {
    DeepSeekFetcher::for_test("sk-test-deepseek", &format!("{}/v1/tools/fetch", stub.base))
}

fn call(h: &mut Harness, url: &str) -> ToolResult {
    h.call("web_fetch", &format!(r#"{{"url":"{url}"}}"#))
}

fn fallback_policy() -> WebFetchPolicy {
    WebFetchPolicy {
        fallback: true,
        prefer_deepseek: false,
    }
}

#[test]
fn a_403_from_curl_falls_back_to_deepseek_and_says_so() {
    let curl_stub = Stub::new(vec![http(403, "text/html", "forbidden")]);
    let ds_stub = Stub::new(vec![deepseek_ok("# Example\n\nFetched by deepseek.")]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(Arc::new(curl), Some(Arc::new(ds)), None, fallback_policy());
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let url = format!("{}/page", curl_stub.base);
    let r = call(&mut h, &url);

    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert_eq!(r.notes.len(), 2, "{:?}", r.notes);
    assert!(
        r.notes.iter().any(|n| n.contains("via deepseek fetch")),
        "{:?}",
        r.notes
    );
    assert!(r.payload.contains("# Example"), "{}", r.payload);
    assert!(r.render().contains("via deepseek fetch"), "{}", r.render());
    // The key never appears in what the model is shown.
    assert!(!r.render().contains("sk-test-deepseek"), "{}", r.render());

    let reqs = ds_stub.requests();
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    let req = &reqs[0];
    let lower = req.to_lowercase();
    assert!(lower.starts_with("post /v1/tools/fetch"), "{req}");
    assert!(
        lower.contains("authorization: bearer sk-test-deepseek"),
        "{req}"
    );
    assert!(lower.contains("content-type: application/json"), "{req}");
    assert!(req.contains(&url), "the url goes in the body: {req}");
}

#[test]
fn a_connection_refused_by_curl_also_falls_back() {
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let ds_stub = Stub::new(vec![deepseek_ok("fallback text")]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(Arc::new(curl), Some(Arc::new(ds)), None, fallback_policy());
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let r = call(&mut h, &format!("http://{dead}/x"));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(r.payload.contains("fallback text"), "{}", r.payload);
    assert!(r.render().contains("via deepseek fetch"), "{}", r.render());
}

#[test]
fn an_empty_curl_body_falls_back() {
    let curl_stub = Stub::new(vec![http(200, "application/pdf", "%PDF-1.4 junk")]);
    let ds_stub = Stub::new(vec![deepseek_ok("real prose")]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(Arc::new(curl), Some(Arc::new(ds)), None, fallback_policy());
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let r = call(&mut h, &format!("{}/page", curl_stub.base));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(r.payload.contains("real prose"), "{}", r.payload);
    assert!(r.render().contains("via deepseek fetch"), "{}", r.render());
}

#[test]
fn a_deepseek_404_after_a_curl_failure_reports_both_reasons() {
    let curl_stub = Stub::new(vec![http(403, "text/html", "forbidden")]);
    let ds_stub = Stub::new(vec![deepseek_404()]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(Arc::new(curl), Some(Arc::new(ds)), None, fallback_policy());
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let r = call(&mut h, &format!("{}/page", curl_stub.base));
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "{:?}",
        r.outcome
    );
    let shown = r.render();
    assert!(
        shown.contains("403"),
        "the curl reason must be there: {shown}"
    );
    assert!(shown.contains("404"), "and the deepseek reason: {shown}");
    assert!(
        shown.contains("No usable content"),
        "including the API's own message: {shown}"
    );
    assert!(shown.contains("deepseek fetch"), "{shown}");
    assert_eq!(ds_stub.requests().len(), 1, "404 is permanent, no retry");
}

/// An empty balance is a fact about the account, not about the page: the fetch that finds it says
/// so in full, and the fetches after that say only that it was already said.
#[test]
fn an_empty_deepseek_balance_is_said_once_per_session() {
    let curl_stub = Stub::new(vec![
        http(403, "text/html", "forbidden"),
        http(403, "text/html", "forbidden"),
    ]);
    let ds_stub = Stub::new(vec![
        (
            402,
            "application/json",
            r#"{"error":{"message":"Insufficient Balance","type":"billing_error"}}"#.to_string(),
        ),
        (
            402,
            "application/json",
            r#"{"error":{"message":"Insufficient Balance","type":"billing_error"}}"#.to_string(),
        ),
    ]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(Arc::new(curl), Some(Arc::new(ds)), None, fallback_policy());
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let url = format!("{}/page", curl_stub.base);

    let first = call(&mut h, &url).render();
    assert!(first.contains("balance is empty (402)"), "{first}");
    assert!(
        first.contains("Insufficient Balance"),
        "the API's own words: {first}"
    );
    assert!(first.contains("Top up"), "{first}");

    let second = call(&mut h, &url).render();
    assert!(second.contains("402 again"), "{second}");
    assert!(
        !second.contains("Top up"),
        "the advice is not repeated on every fetch: {second}"
    );
    assert_eq!(ds_stub.requests().len(), 2, "one ask per fetch");
}

#[test]
fn no_key_means_no_fallback_and_the_missing_key_is_said_once() {
    let dir = std::env::temp_dir().join(format!(
        "letibot-webfetch-nokey-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let providers = dir.join("providers.toml");
    std::fs::write(
        &providers,
        "[deepseek]\nurl = \"https://example.invalid/\"\n",
    )
    .unwrap();

    let curl_stub = Stub::new(vec![
        http(403, "text/html", "forbidden"),
        http(403, "text/html", "forbidden"),
    ]);
    let curl = CurlFetcher::for_test("curl test");
    let fetcher = attach_with(curl, fallback_policy(), Some(&providers), |_| None);
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let url = format!("{}/page", curl_stub.base);

    let first = call(&mut h, &url);
    assert!(matches!(first.outcome, ToolOutcome::Failed { .. }));
    let first_shown = first.render();
    assert!(
        first_shown.contains("deepseek fetch fallback is off"),
        "{first_shown}"
    );
    assert!(!first_shown.contains("via deepseek fetch"), "{first_shown}");
    assert!(first_shown.contains("403"), "{first_shown}");

    let second = call(&mut h, &url);
    let second_shown = second.render();
    assert!(
        !second_shown.contains("deepseek fetch fallback is off"),
        "said once:\n{second_shown}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fallback_off_never_calls_deepseek() {
    let curl_stub = Stub::new(vec![http(403, "text/html", "forbidden")]);
    let ds_stub = Stub::new(vec![deepseek_ok("must not be read")]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(
        Arc::new(curl),
        Some(Arc::new(ds)),
        None,
        WebFetchPolicy {
            fallback: false,
            prefer_deepseek: false,
        },
    );
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let r = call(&mut h, &format!("{}/page", curl_stub.base));
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "{:?}",
        r.outcome
    );
    assert!(!r.render().contains("via deepseek fetch"), "{}", r.render());
    assert!(
        ds_stub.requests().is_empty(),
        "off must not touch the endpoint: {:?}",
        ds_stub.requests()
    );
}

#[test]
fn deepseek_retries_5xx_and_records_one_metric_with_cost() {
    let ds_stub = Stub::new(vec![
        (
            500,
            "application/json",
            r#"{"error":{"message":"temporary","type":"server_error"}}"#.to_string(),
        ),
        deepseek_ok("after retry"),
    ]);
    let ds = stub_deepseek(&ds_stub);
    let req = letibot_tools::builtins::external::web::FetchRequest {
        url: "https://example.com/page".into(),
        format: letibot_tools::builtins::external::web::PageFormat::Markdown,
    };
    let (out, events) = letibot_metrics::capture(|| {
        letibot_tools::builtins::external::web::Fetcher::fetch(&ds, &req)
    });
    let page = out.expect("a retry answers");
    assert!(page.body.contains("after retry"), "{}", page.body);
    assert!(page.notes.iter().any(|n| n.contains("via deepseek fetch")));
    assert_eq!(ds_stub.requests().len(), 2, "one retry on 500");
    let fallback: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "web_fetch.fallback")
        .collect();
    assert_eq!(fallback.len(), 1, "{events:?}");
    assert_eq!(fallback[0].name.as_deref(), Some("deepseek"));
    assert_eq!(fallback[0].outcome.as_deref(), Some("ok"));
    assert_eq!(fallback[0].n[0], Some(1));
    assert_eq!(
        fallback[0].get("cost_micros_usd").and_then(|v| v.as_u64()),
        Some(750)
    );
}

#[test]
fn a_bot_wall_page_falls_back() {
    let curl_stub = Stub::new(vec![http(
        200,
        "text/html",
        "<html><head><title>Just a moment...</title></head>\
         <body>Enable JavaScript and cookies to continue</body></html>",
    )]);
    let ds_stub = Stub::new(vec![deepseek_ok("the page behind the wall")]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(Arc::new(curl), Some(Arc::new(ds)), None, fallback_policy());
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let r = call(&mut h, &format!("{}/page", curl_stub.base));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(
        r.payload.contains("the page behind the wall"),
        "{}",
        r.payload
    );
    assert!(r.render().contains("via deepseek fetch"), "{}", r.render());
}

#[test]
fn prefer_deepseek_asks_deepseek_first_and_keeps_curl_as_fallback() {
    let curl_stub = Stub::new(vec![http(200, "text/plain", "curl text")]);
    let ds_stub = Stub::new(vec![deepseek_ok("# From deepseek")]);
    let curl = CurlFetcher::for_test("curl test");
    let ds = stub_deepseek(&ds_stub);
    let fetcher = compose(
        Arc::new(curl),
        Some(Arc::new(ds)),
        None,
        WebFetchPolicy {
            fallback: true,
            prefer_deepseek: true,
        },
    );
    let mut h = writable_external_harness(ExternalBackends {
        fetch: fetcher,
        ..scripted::attached()
    });
    let r = call(&mut h, &format!("{}/page", curl_stub.base));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(r.payload.contains("# From deepseek"), "{}", r.payload);
    assert!(r.render().contains("via deepseek fetch"), "{}", r.render());
    assert_eq!(ds_stub.requests().len(), 1);
    assert!(
        curl_stub.requests().is_empty(),
        "curl must not be asked first: {:?}",
        curl_stub.requests()
    );
}
