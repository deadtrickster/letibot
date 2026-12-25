//! Brave's budget, its one retry, and the empty-balance notice said once. A local stand-in
//! answers on a schedule; no test here reaches a real API.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use letibot_tools::builtins::external::web::{
    SearchError, SearchProvider, SearchQuery, SearchResults,
};
use letibot_websearch::{Brave, DeepSeek, KeySource};

const BRAVE_HITS: &str = r#"{"web":{"results":[
  {"title":"One","url":"https://example.com/a","description":"a"}
]}}"#;

const NO_BALANCE: &str = r#"{"error":{"message":"Insufficient Balance","type":"billing_error"}}"#;

/// A stand-in whose answer is the same every time and whose **silence** is chosen per request:
/// ask `n` holds the connection for `stall[n]` before it writes. Silence is the point — the
/// failures under test are Brave not answering, which no canned status can produce.
struct Stub {
    url: String,
    asks: Arc<AtomicUsize>,
}

impl Stub {
    fn start(prefix: &str, stall: Vec<Duration>, status: u16, body: &str) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let asks = Arc::new(AtomicUsize::new(0));
        let plan = Arc::new((stall, status, body.to_string()));
        let asks2 = asks.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let plan = plan.clone();
                let asks = asks2.clone();
                // One thread per connection: a request held open in silence must not stop the
                // next one from being read, or there is nothing for the retry to retry into.
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(conn.try_clone().unwrap());
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                    loop {
                        let mut h = String::new();
                        match reader.read_line(&mut h) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if h.trim().is_empty() {
                                    break;
                                }
                            }
                        }
                    }
                    let n = asks.fetch_add(1, Ordering::SeqCst);
                    if let Some(hold) = plan.0.get(n) {
                        std::thread::sleep(*hold);
                    }
                    let mut conn = conn;
                    let _ = write!(
                        &mut conn,
                        "HTTP/1.1 {} X\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        plan.1,
                        plan.2.len(),
                        plan.2
                    );
                    let _ = conn.flush();
                });
            }
        });
        Stub {
            url: format!("http://{addr}/{prefix}"),
            asks,
        }
    }
}

/// A stall long enough that no answer arrives within any budget these tests use, and short
/// enough that the stand-in's thread does not outlive the test binary.
fn silence() -> Duration {
    Duration::from_secs(5)
}

fn query(text: &str) -> SearchQuery {
    SearchQuery {
        query: text.into(),
        max_results: 5,
        site: None,
        safesearch: None,
    }
}

fn brave(stub: &Stub, budget: Duration) -> Brave {
    Brave::with_key_and_timeout("BSA-test-key".into(), KeySource::Flag, &stub.url, budget)
}

fn transport(r: Result<SearchResults, SearchError>) -> String {
    match r {
        Err(SearchError::Transport(why)) => why,
        other => panic!("expected a transport failure, got {other:?}"),
    }
}

fn refused(r: Result<SearchResults, SearchError>) -> String {
    match r {
        Err(SearchError::Refused(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_brave_that_never_answers_is_asked_twice_and_says_so() {
    // Two asks, each held past the budget: the second is the point of the change, and the
    // sentence has to say both the budget and that anything was tried at all.
    let stub = Stub::start(
        "res/v1/web/search",
        vec![silence(), silence()],
        200,
        BRAVE_HITS,
    );
    let started = std::time::Instant::now();
    let why = transport(brave(&stub, Duration::from_secs(1)).search(&query("rust")));
    let elapsed = started.elapsed();

    assert!(why.contains("timed out after 1s"), "{why}");
    assert!(
        why.contains("2 attempts"),
        "the retry is in the sentence: {why}"
    );
    assert_eq!(
        stub.asks.load(Ordering::SeqCst),
        2,
        "asked, then asked again"
    );
    // Two budgets, not the stub's silence: the retry is bounded by the same budget it retried.
    assert!(
        elapsed >= Duration::from_millis(1800) && elapsed < Duration::from_secs(4),
        "{elapsed:?}"
    );
}

#[test]
fn the_second_ask_is_what_answered() {
    // The shape the operator actually hits: Brave's answer time spikes, and the next request is
    // served. Without the retry this query fails and the model is told there is no answer.
    let stub = Stub::start(
        "res/v1/web/search",
        vec![Duration::from_millis(1500)],
        200,
        BRAVE_HITS,
    );
    let out = brave(&stub, Duration::from_secs(1))
        .search(&query("rust"))
        .expect("the retry answered");
    assert_eq!(out.hits.len(), 1, "{:?}", out.hits);
    assert_eq!(stub.asks.load(Ordering::SeqCst), 2);
}

#[test]
fn a_status_brave_chose_is_not_asked_again() {
    // A 429 is Brave saying what it means. Asking twice turns one rate-limit into two, and the
    // second answer would be a second rate-limit for a query nobody should have re-sent.
    let stub = Stub::start("res/v1/web/search", vec![], 429, "{}");
    let r = brave(&stub, Duration::from_secs(1)).search(&query("rust"));
    match r {
        Err(SearchError::Refused(why)) => assert!(why.contains("429"), "{why}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        stub.asks.load(Ordering::SeqCst),
        1,
        "a status is not retried"
    );
}

#[test]
fn an_empty_balance_is_said_once_and_the_repeat_is_short() {
    let stub = Stub::start("v1/tools/search", vec![], 402, NO_BALANCE);
    let ds = DeepSeek::with_key(
        "sk-test-key".into(),
        "$DEEPSEEK_API_KEY".to_string(),
        &stub.url,
    );

    let first = refused(ds.search(&query("rust")));
    assert!(first.contains("insufficient balance"), "{first}");
    assert!(
        first.contains("Insufficient Balance"),
        "the API's own words: {first}"
    );

    let second = refused(ds.search(&query("rust again")));
    assert!(second.contains("402 again"), "{second}");
    assert!(
        !second.contains("top up"),
        "the advice is said once, not on every query: {second}"
    );
    assert_eq!(stub.asks.load(Ordering::SeqCst), 2);
}
