//! The bot check: what a blocked read looks like from the tool, and what the optional solver
//! does about it. Every answer here comes from a local stand-in — no site is asked, and no
//! FlareSolverr is installed.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_tools::builtins::external::scripted;
use letibot_tools::builtins::external::web::{FetchError, FetchRequest, Fetcher, PageFormat};
use letibot_tools::testing::{Harness, writable_external_harness};
use letibot_tools::{ExternalBackends, ToolResult};
use letibot_transcript::ToolOutcome;
use letibot_webfetch::{
    CONNECT_TIMEOUT, CurlFetcher, DeepSeekFetcher, SolverFetcher, TIMEOUT, WebFetchPolicy, compose,
};

/// A stand-in site. Each connection gets the next raw response, and the request that earned it
/// is kept so a test can say what was asked.
struct Stub {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Stub {
    fn new(responses: Vec<String>) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (seen2, stop2) = (seen.clone(), Arc::new(AtomicBool::new(false)));
        let stop = stop2.clone();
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
                // Nothing left to serve means the fetch asked more times than the test allows:
                // answer 500 so the test fails on its own assertion rather than on a hang.
                let resp = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| http(500, "", "queue drained"));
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

/// A response with extra header lines, which is where a checker says its own name.
fn http(status: u16, extra_headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} X\r\nContent-Type: text/html; charset=utf-8\r\n{extra_headers}\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn http_json(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

const CF_CHALLENGE: &str = "<html><head><title>Just a moment...</title>\
    <script src=\"/cdn-cgi/challenge-platform/h/b/orchestrate/chl_page/v1?query\"></script>\
    </head><body><h1>Just a moment...</h1>\
    <p>Enable JavaScript and cookies to continue</p></body></html>";

const AKAMAI_BLOCK: &str = "<html><head><title>Access Denied</title></head><body>\
    <h1>Access Denied</h1><p>Reference #1.1d5b2b17.1764000000.3a2b1c</p></body></html>";

const REAL_PAGE: &str = "<html><head><title>The page</title></head><body><h1>The page</h1>\
    <p>the prose the challenge was standing in front of</p></body></html>";

fn call(h: &mut Harness, url: &str) -> ToolResult {
    h.call("web_fetch", &format!(r#"{{"url":"{url}"}}"#))
}

/// What was sent with a recorded request, parsed.
fn json_body(request: &str) -> serde_json::Value {
    let body = request
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("");
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{body} did not parse: {e}"))
}

/// The failure as the model is shown it: the reason and the guidance in one string.
fn failed(r: &ToolResult) -> String {
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "expected a failure, got {:?}",
        r.outcome
    );
    r.render()
}

fn policy(fallback: bool) -> WebFetchPolicy {
    WebFetchPolicy {
        fallback,
        prefer_deepseek: false,
    }
}

fn harness(fetch: Arc<dyn Fetcher>) -> Harness {
    writable_external_harness(ExternalBackends {
        fetch,
        ..scripted::attached()
    })
}

/// curl alone, no fallback and no solver: the box that declines both.
fn curl_only(curl: CurlFetcher) -> Arc<dyn Fetcher> {
    compose(Arc::new(curl), None, None, policy(false))
}

/// A FlareSolverr `request.get` answer carrying the page the site would not give curl.
fn solved_page(body: &str) -> String {
    let solution = serde_json::json!({
        "status": "ok",
        "message": "Success",
        "time": 1234,
        "solution": {
            "url": "https://site.example/page",
            "status": 200,
            "headers": {"content-type": "text/html; charset=utf-8"},
            "response": body,
        }
    });
    http_json(200, &solution.to_string())
}

// ---------------------------------------------------------------------------
// naming the check
// ---------------------------------------------------------------------------

#[test]
fn a_cloudflare_403_says_who_blocked_it_and_what_a_person_can_do() {
    let site = Stub::new(vec![http(403, "", CF_CHALLENGE)]);
    let mut h = harness(curl_only(CurlFetcher::for_test("curl test")));
    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    assert!(shown.contains("bot check"), "{shown}");
    assert!(shown.contains("Cloudflare"), "{shown}");
    assert!(shown.contains("403"), "{shown}");
    // The guidance is the part that is actionable: a browser answers the challenge.
    assert!(
        shown.contains("answers automated clients with a browser challenge"),
        "{shown}"
    );
    assert!(shown.contains("browser"), "{shown}");
}

#[test]
fn a_plain_403_is_still_the_answer_of_a_page_and_not_a_bot_check() {
    // `server: cloudflare` is how a thousand honest sites answer. A refusal with no challenge
    // in it is a fact about the address, and the message must not claim otherwise.
    let site = Stub::new(vec![http(
        403,
        "server: cloudflare\r\ncf-ray: 8a1b2c3d4e5f6789-FRA\r\n",
        "<html><body><p>your company policy blocks this</p></body></html>",
    )]);
    let mut h = harness(curl_only(CurlFetcher::for_test("curl test")));
    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    assert!(shown.contains("403"), "{shown}");
    assert!(
        !shown.contains("bot check"),
        "a refusal with no challenge in it is not a bot check: {shown}"
    );
}

#[test]
fn a_challenge_at_503_is_a_bot_check_too() {
    let site = Stub::new(vec![http(503, "", CF_CHALLENGE)]);
    let mut h = harness(curl_only(CurlFetcher::for_test("curl test")));
    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    assert!(
        shown.contains("bot check") && shown.contains("Cloudflare"),
        "{shown}"
    );
    assert!(shown.contains("503"), "{shown}");
}

#[test]
fn a_checker_names_itself_from_its_header_alone() {
    // `x-datadome` is DataDome saying its name; the body is a plain refusal with no marker in it.
    let site = Stub::new(vec![http(
        403,
        "x-datadome: protected\r\n",
        "<html><body><p>Access denied</p></body></html>",
    )]);
    let mut h = harness(curl_only(CurlFetcher::for_test("curl test")));
    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    assert!(shown.contains("DataDome"), "{shown}");
}

#[test]
fn a_checker_names_itself_from_its_page() {
    let site = Stub::new(vec![http(403, "", AKAMAI_BLOCK)]);
    let mut h = harness(curl_only(CurlFetcher::for_test("curl test")));
    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    assert!(shown.contains("Akamai"), "{shown}");
}

// ---------------------------------------------------------------------------
// the solver
// ---------------------------------------------------------------------------

#[test]
fn the_solver_reads_what_curl_was_blocked_from_reading() {
    let site = Stub::new(vec![http(403, "", CF_CHALLENGE)]);
    let solver = Stub::new(vec![solved_page(REAL_PAGE)]);
    let curl = Arc::new(CurlFetcher::for_test("curl test"));
    let fetch = SolverFetcher::for_test(&format!("{}/v1", solver.base)).wrap(curl);
    let mut h = harness(fetch);

    let r = call(&mut h, &format!("{}/page", site.base));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(
        r.payload
            .contains("the prose the challenge was standing in front of"),
        "{}",
        r.payload
    );
    // The page says who read it: a solver's answer is not the same evidence as curl's.
    assert!(r.render().contains("challenge solver"), "{}", r.render());
    assert!(r.render().contains(&solver.base), "{}", r.render());

    // And the solver was asked the FlareSolverr question, in FlareSolverr's words. Read as JSON
    // rather than as bytes: the client's own spacing is not what a solver has to honour.
    let reqs = solver.requests();
    assert_eq!(reqs.len(), 1, "{reqs:?}");
    let asked = &reqs[0];
    assert!(asked.starts_with("POST /v1"), "{asked}");
    let body = json_body(asked);
    assert_eq!(body["cmd"], "request.get", "{asked}");
    assert_eq!(
        body["url"],
        format!("{}/page", site.base),
        "the url goes in the request: {asked}"
    );
    assert!(
        body["maxTimeout"].is_number(),
        "the budget travels with the ask: {asked}"
    );
}

#[test]
fn the_solver_is_not_asked_for_a_page_that_was_simply_not_there() {
    // A 404 is the site's answer, not a check. Asking a headless browser to re-earn it would
    // cost a browser start for a fact the site already gave.
    let site = Stub::new(vec![http(
        404,
        "",
        "<html><body>no such page</body></html>",
    )]);
    let solver = Stub::new(vec![solved_page(REAL_PAGE)]);
    let curl = Arc::new(CurlFetcher::for_test("curl test"));
    let fetch = SolverFetcher::for_test(&format!("{}/v1", solver.base)).wrap(curl);
    let mut h = harness(fetch);

    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    assert!(shown.contains("404"), "{shown}");
    assert!(solver.requests().is_empty(), "{:?}", solver.requests());
}

#[test]
fn the_solver_is_not_asked_when_curl_gets_the_page() {
    let site = Stub::new(vec![http(200, "", REAL_PAGE)]);
    let solver = Stub::new(vec![solved_page(REAL_PAGE)]);
    let curl = Arc::new(CurlFetcher::for_test("curl test"));
    let fetch = SolverFetcher::for_test(&format!("{}/v1", solver.base)).wrap(curl);
    let mut h = harness(fetch);

    let r = call(&mut h, &format!("{}/page", site.base));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(solver.requests().is_empty(), "{:?}", solver.requests());
    assert!(!r.render().contains("solver"), "{}", r.render());
}

#[test]
fn a_solver_that_cannot_get_through_leaves_the_bot_check_and_says_why() {
    let site = Stub::new(vec![http(403, "", CF_CHALLENGE)]);
    let solver = Stub::new(vec![http_json(
        200,
        r#"{"status":"error","message":"TimeoutError: navigation timed out"}"#,
    )]);
    let curl = Arc::new(CurlFetcher::for_test("curl test"));
    let fetch = SolverFetcher::for_test(&format!("{}/v1", solver.base)).wrap(curl);
    let mut h = harness(fetch);

    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    // The check is still the fact, and the second attempt is now part of the record.
    assert!(
        shown.contains("bot check") && shown.contains("Cloudflare"),
        "{shown}"
    );
    assert!(shown.contains("solver"), "{shown}");
    assert!(
        shown.contains("navigation timed out"),
        "the solver's own reason is what the operator needs: {shown}"
    );
    assert_eq!(solver.requests().len(), 1, "{:?}", solver.requests());
}

#[test]
fn no_solver_configured_changes_nothing_at_all() {
    // The same blocked page on a box without the setting: the message names the checker and the
    // browser, and says nothing about a solver that was never configured.
    let site = Stub::new(vec![http(403, "", CF_CHALLENGE)]);
    let mut h = harness(curl_only(CurlFetcher::for_test("curl test")));
    let shown = failed(&call(&mut h, &format!("{}/page", site.base)));
    assert!(shown.contains("Cloudflare"), "{shown}");
    assert!(!shown.contains("solver"), "{shown}");
    assert_eq!(site.requests().len(), 1, "{:?}", site.requests());
}

#[test]
fn a_blocked_page_still_reaches_the_deepseek_fallback() {
    // The solver is one more path, not a replacement for the one that was there: with no solver
    // configured, a bot check is exactly the kind of curl failure the fallback exists for.
    let site = Stub::new(vec![http(403, "", CF_CHALLENGE)]);
    let ds = Stub::new(vec![http_json(
        200,
        r#"{"title":"Example","content":"Fetched by the other path."}"#,
    )]);
    let curl = Arc::new(CurlFetcher::for_test("curl test"));
    let deepseek = Arc::new(DeepSeekFetcher::for_test(
        "sk-test",
        &format!("{}/v1/tools/fetch", ds.base),
    ));
    let fetch = compose(curl, Some(deepseek), None, policy(true));
    let mut h = harness(fetch);

    let r = call(&mut h, &format!("{}/page", site.base));
    assert_eq!(r.outcome, ToolOutcome::Ok, "{}", r.render());
    assert!(
        r.payload.contains("Fetched by the other path"),
        "{}",
        r.payload
    );
}

// ---------------------------------------------------------------------------
// the budget
// ---------------------------------------------------------------------------

#[test]
fn the_fetch_budget_is_the_one_a_patient_shell_would_get() {
    // 30s total, with no connect budget of its own, was shorter than the shell the operator
    // reaches for: the shell tries every address the name resolves to and spends its 30s on the
    // body alone. Raising the total and giving the connect its own number is what makes the
    // fetch as patient as the person using it.
    assert_eq!(TIMEOUT, Duration::from_secs(60));
    assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(10));
    assert!(
        CONNECT_TIMEOUT < TIMEOUT,
        "the connect cannot eat the whole total"
    );
}

#[test]
fn a_page_that_never_answers_fails_at_the_budget_rather_than_at_the_turn() {
    // A stand-in that accepts the connection and then says nothing: without `--max-time` this
    // fetch hangs, and the turn holding it hangs with it.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    // Nonblocking with its own short sleep: a blocking `accept` cannot be stopped, because the
    // cloned listener holds the descriptor open past `drop(listener)` and the join waits forever.
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let accept = listener.try_clone().unwrap();
    let held = std::thread::spawn(move || {
        let mut kept: Vec<std::net::TcpStream> = Vec::new();
        while !stop2.load(Ordering::Relaxed) {
            match accept.accept() {
                Ok((sock, _)) => {
                    // Kept open and never answered: the client's own budget is the only way out.
                    kept.push(sock);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    let curl = CurlFetcher::for_test("curl test").with_timeout(Duration::from_secs(2));
    let began = std::time::Instant::now();
    let r = curl.fetch(&FetchRequest {
        url: format!("{}/page", base),
        format: PageFormat::Markdown,
    });
    let took = began.elapsed();
    stop.store(true, Ordering::Relaxed);
    drop(listener);
    let _ = held.join();

    // The budget is what ended it, and the sentence says so: a curl timeout, not a status and
    // not a silent empty page.
    let why = match &r {
        Err(FetchError::Transport(why)) => why.clone(),
        other => panic!("a stalled page is a transport failure, got {other:?}"),
    };
    assert!(why.contains("timed out"), "{why}");
    assert!(
        took < Duration::from_secs(10),
        "the budget is what ends this, and it took {took:?}"
    );
}
