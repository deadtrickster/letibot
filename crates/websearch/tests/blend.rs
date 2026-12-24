//! Canned Brave and DeepSeek endpoints: the wire, the merge, fallback, one key, and metrics.
//! No test here reaches a real API.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_tools::builtins::external::web::{
    SafeSearch, SearchError, SearchProvider, SearchQuery, SearchRange,
};
use letibot_websearch::{Brave, DeepSeek, KeySource, Mode, Router, SearchConfig, Source, assemble};

#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
    delay: Duration,
}

impl Reply {
    fn ok(body: &str) -> Reply {
        Reply {
            status: 200,
            body: body.to_string(),
            delay: Duration::ZERO,
        }
    }
}

struct Request {
    method: String,
    target: String,
    headers: String,
    body: String,
}

struct Stub {
    url: String,
    seen: Arc<Mutex<Vec<Request>>>,
    calls: Arc<AtomicUsize>,
}

impl Stub {
    fn start(prefix: &str, reply: Reply) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen2 = seen.clone();
        let calls2 = calls.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                calls2.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let target = parts.next().unwrap_or("").to_string();
                let mut headers = String::new();
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 {
                        break;
                    }
                    if h == "\r\n" || h == "\n" || h.trim().is_empty() {
                        break;
                    }
                    headers.push_str(&h);
                    if let Some((name, value)) = h.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        content_len = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body);
                }
                seen2.lock().unwrap().push(Request {
                    method,
                    target,
                    headers,
                    body: String::from_utf8_lossy(&body).to_string(),
                });
                if !reply.delay.is_zero() {
                    std::thread::sleep(reply.delay);
                }
                let _ = write!(
                    conn,
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.body.len(),
                    reply.body
                );
            }
        });
        Stub {
            url: format!("http://{addr}/{prefix}"),
            seen,
            calls,
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| Request {
                method: r.method.clone(),
                target: r.target.clone(),
                headers: r.headers.clone(),
                body: r.body.clone(),
            })
            .collect()
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn query_param(target: &str, name: &str) -> Option<String> {
    let query = target.split_once('?')?.1;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == name {
            return Some(percent_decode(v));
        }
    }
    None
}

const BRAVE_HITS: &str = r#"{
  "web": {"results": [
    {"title": "Both Page", "url": "https://example.com/page/", "description": "brave snippet"},
    {"title": "Brave Only", "url": "https://brave.test/a", "description": "b"},
    {"title": "Utm Page", "url": "https://utm.test/x?utm_source=a&id=1#frag", "description": "u"}
  ]}
}"#;

const DEEPSEEK_HITS: &str = r#"{
  "results": [
    {"title": "DS First", "url": "https://ds.test/first", "snippet": "d1"},
    {"title": "Both Page", "url": "HTTPS://EXAMPLE.COM/page?utm_medium=x#sec", "snippet": "ds"},
    {"title": "DS Third", "url": "https://ds.test/third", "snippet": "d3"}
  ]
}"#;

fn brave_stub() -> Stub {
    Stub::start("res/v1/web/search", Reply::ok(BRAVE_HITS))
}

fn deepseek_stub() -> Stub {
    Stub::start("v1/tools/search", Reply::ok(DEEPSEEK_HITS))
}

fn brave_provider(stub: &Stub) -> Arc<dyn SearchProvider> {
    Arc::new(Brave::with_key(
        "BSA-test-key".into(),
        KeySource::Env("BRAVE_API_KEY"),
        &stub.url,
    ))
}

fn deepseek_provider(stub: &Stub) -> Arc<dyn SearchProvider> {
    Arc::new(DeepSeek::with_key(
        "sk-test-key".into(),
        "$DEEPSEEK_API_KEY".to_string(),
        &stub.url,
    ))
}

fn query(text: &str, max_results: usize) -> SearchQuery {
    SearchQuery {
        query: text.into(),
        max_results,
        site: None,
        safesearch: None,
    }
}

#[test]
fn the_blend_dedupes_urls_and_ranks_overlaps_first() {
    let b = brave_stub();
    let d = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&b)),
            (Source::DeepSeek, deepseek_provider(&d)),
        ],
        Mode::Blend,
    );
    let out = router.search(&query("rust", 10)).expect("both answered");

    let got: Vec<(&str, &str)> = out
        .hits
        .iter()
        .map(|h| (h.title.as_str(), h.source.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("Both Page", "both"),
            ("DS First", "deepseek"),
            ("Brave Only", "brave"),
            ("Utm Page", "brave"),
            ("DS Third", "deepseek"),
        ],
        "overlaps first, then the rest interleaved by rank; URLs deduped by scheme, slash, utm_* and fragment"
    );
    assert_eq!(out.hits.len(), 5);
    assert_eq!(out.considered, 5);
    assert!(
        b.call_count() == 1 && d.call_count() == 1,
        "both were asked once"
    );
    assert!(out.notes.is_empty(), "{:?}", out.notes);
}

#[test]
fn one_source_down_still_answers_with_a_note() {
    let b = Stub::start(
        "res/v1/web/search",
        Reply {
            status: 500,
            body: r#"{"error":{"message":"boom"}}"#.into(),
            delay: Duration::ZERO,
        },
    );
    let d = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&b)),
            (Source::DeepSeek, deepseek_provider(&d)),
        ],
        Mode::Blend,
    );
    let out = router
        .search(&query("rust", 5))
        .expect("one source answered");
    assert_eq!(out.hits.len(), 3);
    assert!(out.hits.iter().all(|h| h.source == "deepseek"));
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
    assert!(out.notes[0].contains("brave"), "{:?}", out.notes);
    assert!(!out.notes[0].contains('\n'), "{:?}", out.notes);
}

#[test]
fn a_timeout_still_returns_the_other_source() {
    let b = Stub::start(
        "res/v1/web/search",
        Reply {
            status: 200,
            body: BRAVE_HITS.into(),
            delay: Duration::from_millis(1500),
        },
    );
    let d = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&b)),
            (Source::DeepSeek, deepseek_provider(&d)),
        ],
        Mode::Blend,
    )
    .with_timeout(Duration::from_millis(400));
    let started = std::time::Instant::now();
    let out = router
        .search(&query("rust", 5))
        .expect("fast source answered");
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "returned after the overall deadline: {:?}",
        started.elapsed()
    );
    assert_eq!(out.hits.len(), 3);
    assert!(out.hits.iter().all(|h| h.source == "deepseek"));
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
    assert!(out.notes[0].contains("timed out"), "{:?}", out.notes);
}

#[test]
fn fallback_asks_the_second_source_only_on_failure_or_empty() {
    let b = brave_stub();
    let d = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&b)),
            (Source::DeepSeek, deepseek_provider(&d)),
        ],
        Mode::Fallback,
    );
    let out = router.search(&query("rust", 5)).expect("first answered");
    assert_eq!(out.hits.len(), 3);
    assert!(out.hits.iter().all(|h| h.source == "brave"));
    assert_eq!(d.call_count(), 0, "fallback must not ask the second source");

    // A first source that fails asks the second and says why.
    let down = Stub::start(
        "res/v1/web/search",
        Reply {
            status: 500,
            body: r#"{"error":{"message":"boom"}}"#.into(),
            delay: Duration::ZERO,
        },
    );
    let d2 = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&down)),
            (Source::DeepSeek, deepseek_provider(&d2)),
        ],
        Mode::Fallback,
    );
    let out = router.search(&query("rust", 5)).expect("second answered");
    assert_eq!(out.hits.len(), 3);
    assert!(out.hits.iter().all(|h| h.source == "deepseek"));
    assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
    assert!(out.notes[0].contains("brave"), "{:?}", out.notes);

    // A first source that returns nothing also asks the second.
    let empty = Stub::start("res/v1/web/search", Reply::ok(r#"{"web":{"results":[]}}"#));
    let d3 = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&empty)),
            (Source::DeepSeek, deepseek_provider(&d3)),
        ],
        Mode::Fallback,
    );
    let out = router.search(&query("rust", 5)).expect("second answered");
    assert_eq!(out.hits.len(), 3);
    assert_eq!(d3.call_count(), 1);
}

#[test]
fn one_key_means_one_source() {
    let b = brave_stub();
    let d = deepseek_stub();
    let config = SearchConfig {
        sources: vec![Source::Brave, Source::DeepSeek],
        mode: Mode::Blend,
    };
    let only_brave =
        assemble(&config, vec![(Source::Brave, brave_provider(&b))]).expect("brave alone attaches");
    let out = only_brave
        .search(&query("rust", 5))
        .expect("brave answered");
    assert!(out.hits.iter().all(|h| h.source == "brave"));
    assert_eq!(d.call_count(), 0, "the missing key must not be called");
    assert!(
        !only_brave.describe().contains("DeepSeek"),
        "{}",
        only_brave.describe()
    );

    let b2 = brave_stub();
    let d2 = deepseek_stub();
    let only_deepseek = assemble(&config, vec![(Source::DeepSeek, deepseek_provider(&d2))])
        .expect("deepseek alone attaches");
    let out = only_deepseek
        .search(&query("rust", 5))
        .expect("deepseek answered");
    assert!(out.hits.iter().all(|h| h.source == "deepseek"));
    assert_eq!(b2.call_count(), 0);
    assert!(
        !only_deepseek.describe().contains("Brave"),
        "{}",
        only_deepseek.describe()
    );

    let none = assemble(&config, vec![]);
    assert!(none.is_err());
}

#[test]
fn operators_in_the_query_reach_both_sources_byte_identical() {
    let b = brave_stub();
    let d = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&b)),
            (Source::DeepSeek, deepseek_provider(&d)),
        ],
        Mode::Blend,
    );
    let asked = r#"rust "ownership" site:doc.rust-lang.org filetype:pdf"#;
    router.search(&query(asked, 5)).expect("both answered");

    let breq = b.requests();
    let dreq = d.requests();
    let bq = query_param(&breq[0].target, "q").expect("brave q");
    let body: serde_json::Value = serde_json::from_str(&dreq[0].body).unwrap();
    let dq = body["query"].as_str().expect("deepseek query");
    assert_eq!(bq, asked, "brave query was rewritten");
    assert_eq!(dq, asked, "deepseek query was rewritten");
}

#[test]
fn a_date_range_reaches_both_sources_in_each_engine_form() {
    let b = brave_stub();
    let d = deepseek_stub();
    let router = Router::new(
        vec![
            (Source::Brave, brave_provider(&b)),
            (Source::DeepSeek, deepseek_provider(&d)),
        ],
        Mode::Blend,
    );
    let range = SearchRange {
        since: Some("2024-01-01".into()),
        until: Some("2024-12-31".into()),
    };
    router
        .search_in(&query("rust", 5), &range)
        .expect("both answered");

    let bq = query_param(&b.requests()[0].target, "freshness").expect("brave freshness");
    assert_eq!(bq, "2024-01-01to2024-12-31");
    let body: serde_json::Value = serde_json::from_str(&d.requests()[0].body).unwrap();
    assert_eq!(
        body["query"].as_str(),
        Some("rust after:2024-01-01 before:2024-12-31")
    );
}

#[test]
fn deepseek_answer_is_parsed_and_wire_carries_bearer_json() {
    let d = Stub::start(
        "v1/tools/search",
        Reply::ok(
            r#"{
              "results": [
                {"rerank_score": 2.4, "title": "DeepSeek V4", "url": "https://ds.test/v4",
                 "snippet": "short text", "summary": "long text", "content": "",
                 "site_name": null, "site_icon": null, "date": null, "authority": 3},
                {"rerank_score": 1.2, "title": "No URL", "url": "",
                 "snippet": "skipped", "summary": "", "content": "",
                 "site_name": null, "site_icon": null, "date": null, "authority": -1}
              ]
            }"#,
        ),
    );
    let p = deepseek_provider(&d);
    let out = p.search(&query("deepseek search", 5)).expect("200");
    let reqs = d.requests();
    assert_eq!(reqs[0].method, "POST");
    assert!(
        reqs[0]
            .headers
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-test-key")
    );
    assert!(
        reqs[0]
            .headers
            .to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    let body: serde_json::Value = serde_json::from_str(&reqs[0].body).unwrap();
    assert_eq!(body["query"].as_str(), Some("deepseek search"));
    assert_eq!(body["count"], 5);

    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].title, "DeepSeek V4");
    assert_eq!(out.hits[0].url, "https://ds.test/v4");
    assert_eq!(out.hits[0].snippet, "short text");
    assert_eq!(out.hits[0].source, "deepseek");
    assert_eq!(out.considered, 2);
    assert_eq!(out.provider, "DeepSeek Search");
    assert!(out.notes.is_empty());
}

#[test]
fn deepseek_permanent_errors_are_refused_without_the_key() {
    for status in [400u16, 401, 402, 403] {
        let d = Stub::start(
            "v1/tools/search",
            Reply {
                status,
                body: r#"{"error":{"message":"no","type":"invalid_request_error","param":null,"code":"invalid_request_error"}}"#.into(),
                delay: Duration::ZERO,
            },
        );
        let p = deepseek_provider(&d);
        let e = p.search(&query("x", 1)).expect_err("status");
        match e {
            SearchError::Refused(m) => {
                assert!(m.contains(&status.to_string()), "{m}");
                assert!(
                    !m.contains("sk-test-key"),
                    "the key leaked into a refusal: {m}"
                );
            }
            other => panic!("{status} must be a refusal, got {other:?}"),
        }
        assert_eq!(d.call_count(), 1, "{status} must not be retried");
    }
}

#[test]
fn metrics_count_each_source_and_deepseek_carries_cost() {
    let b = brave_stub();
    let d = deepseek_stub();
    let ((), events) = letibot_metrics::capture(|| {
        brave_provider(&b).search(&query("rust", 5)).unwrap();
        deepseek_provider(&d).search(&query("rust", 5)).unwrap();
    });
    let rows: Vec<_> = events
        .iter()
        .filter(|e| e.kind == letibot_metrics::kind::SEARCH_CALL)
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let brave = rows
        .iter()
        .find(|e| e.name.as_deref() == Some("brave"))
        .unwrap();
    assert_eq!(brave.outcome.as_deref(), Some("ok"));
    assert_eq!(brave.n[0], Some(3));
    assert_eq!(brave.get("cost_micros_usd"), None);
    let ds = rows
        .iter()
        .find(|e| e.name.as_deref() == Some("deepseek"))
        .unwrap();
    assert_eq!(ds.outcome.as_deref(), Some("ok"));
    assert_eq!(ds.n[0], Some(3));
    assert_eq!(
        ds.get("cost_micros_usd").and_then(|v| v.as_u64()),
        Some(750)
    );
}

#[test]
fn strict_safesearch_drops_the_source_with_no_safe_search_option() {
    for mode in [Mode::Blend, Mode::Fallback] {
        let b = brave_stub();
        let d = deepseek_stub();
        let router = Router::new(
            vec![
                (Source::Brave, brave_provider(&b)),
                (Source::DeepSeek, deepseek_provider(&d)),
            ],
            mode,
        );
        let mut q = query("rust", 5);
        q.safesearch = Some(SafeSearch::Strict);
        let out = router.search(&q).expect("brave answered");
        assert_eq!(d.call_count(), 0, "{mode:?}: deepseek must not be asked");
        assert_eq!(b.call_count(), 1, "{mode:?}: brave was asked once");
        assert!(
            out.hits.iter().all(|h| h.source == "brave"),
            "{mode:?}: {:?}",
            out.hits
        );
        assert_eq!(out.notes.len(), 1, "{mode:?}: {:?}", out.notes);
        assert!(
            out.notes[0].contains("deepseek"),
            "{mode:?}: {:?}",
            out.notes
        );
        assert!(out.notes[0].contains("strict"), "{mode:?}: {:?}", out.notes);
        let line = b.requests()[0].target.clone();
        assert!(line.contains("safesearch=strict"), "{mode:?}: {line}");
    }
}

#[test]
fn moderate_and_off_still_ask_every_source() {
    for level in [SafeSearch::Moderate, SafeSearch::Off] {
        let b = brave_stub();
        let d = deepseek_stub();
        let router = Router::new(
            vec![
                (Source::Brave, brave_provider(&b)),
                (Source::DeepSeek, deepseek_provider(&d)),
            ],
            Mode::Blend,
        );
        let mut q = query("rust", 5);
        q.safesearch = Some(level);
        let out = router.search(&q).expect("both answered");
        assert!(
            b.call_count() == 1 && d.call_count() == 1,
            "{}: both sources were asked",
            level.as_str()
        );
        assert!(out.notes.is_empty(), "{}: {:?}", level.as_str(), out.notes);
        let line = b.requests()[0].target.clone();
        assert!(
            line.contains(&format!("safesearch={}", level.as_str())),
            "{line}"
        );
    }
}

#[test]
fn a_strict_search_with_only_an_unsupported_source_is_refused_not_answered() {
    let d = deepseek_stub();
    let mut q = query("rust", 5);
    q.safesearch = Some(SafeSearch::Strict);

    // One source attached is that provider itself, with no Router to drop it.
    let p = deepseek_provider(&d);
    let e = p
        .search(&q)
        .expect_err("deepseek has no safe-search option");
    assert!(
        matches!(&e, SearchError::Refused(m) if m.contains("safe-search")),
        "{e:?}"
    );
    assert_eq!(d.call_count(), 0, "nothing may leave the box");

    // A Router left with nothing after the drop says which source went.
    let router = Router::new(vec![(Source::DeepSeek, p)], Mode::Blend);
    let e = router.search(&q).expect_err("every source dropped");
    assert!(
        matches!(&e, SearchError::Refused(m) if m.contains("deepseek")),
        "{e:?}"
    );
    assert_eq!(d.call_count(), 0);
}
