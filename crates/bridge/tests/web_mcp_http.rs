//! R619: `letibot-mcp web` over streamable HTTP. Initialize and `tools/list` name exactly the two
//! web tools with the built-in tools' own schemas, a request without the bearer is 401, and
//! `web_fetch` reads a local page. No test here leaves this box: the page is a loopback stand-in
//! and the fetcher is the one whose host check a fixture turns off.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use letibot_bridge::web::{self, Web};
use letibot_tools::builtins::external::web::{
    SearchProvider, UnavailableSearch, WebFetch, WebSearch,
};
use letibot_tools::runtime::Tool;
use letibot_webfetch::CurlFetcher;
use serde_json::{Value, json};

const TOKEN: &str = "r619-test-token-not-a-real-one";

/// One HTTP exchange over a socket of its own: the status and the body, whatever the status.
/// `Connection: close` on every request, so the whole answer is read to the end of the socket.
fn exchange(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect");
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).expect("write the head");
    if let Some(b) = body {
        s.write_all(b.as_bytes()).expect("write the body");
    }
    s.flush().expect("flush");
    s.set_read_timeout(Some(Duration::from_secs(60)))
        .expect("timeout");
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read the answer");
    let text = String::from_utf8(raw).expect("utf-8");
    let (head, body) = text.split_once("\r\n\r\n").expect("a response head");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .expect("a status code");
    (status, body.to_string())
}

/// The server, over backends handed in: a search with no provider attached, and the fetcher whose
/// host check is off so the stand-in on loopback is a page like any other.
struct Fixture {
    addr: SocketAddr,
    _dir: TempDir,
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-mcp-web-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn start(
        tag: &str,
        fetch: Arc<dyn letibot_tools::builtins::external::web::Fetcher>,
    ) -> Fixture {
        let dir = TempDir::new(tag);
        let tokens = dir.0.join("token");
        std::fs::write(&tokens, format!("{TOKEN}\n")).expect("write the token file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o600))
                .expect("0600");
        }
        // The token reaches the server the way the operator hands it over, through its file.
        let token = web::read_token(&tokens).expect("the token file is 0600 and not empty");
        // No provider key was configured for this fixture, and the server must still answer the
        // tool list; the sentence names what is missing.
        let unconfigured = "no configured search source has a key (brave, deepseek)".to_string();
        let server = Arc::new(Web {
            search: Err(unconfigured),
            fetch: Ok(fetch),
        });
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || web::serve(listener, server, Arc::new(token)));
        Fixture { addr, _dir: dir }
    }

    /// One JSON-RPC request with the bearer, or without one when `token` is `None`.
    fn post(&self, token: Option<&str>, body: &Value) -> (u16, String) {
        let auth = format!("Bearer {}", token.unwrap_or_default());
        let mut headers: Vec<(&str, &str)> = vec![
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ];
        if token.is_some() {
            headers.push(("Authorization", &auth));
        }
        exchange(self.addr, "POST", "/mcp", &headers, Some(&body.to_string()))
    }

    fn post_json(&self, body: &Value) -> Value {
        let (status, text) = self.post(Some(TOKEN), body);
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
    }
}

/// A loopback page: one request, one HTML answer, then the listener goes.
fn standin(html: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the stand-in");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let _ = write!(
                sock,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{html}",
                html.len()
            );
            let _ = sock.flush();
            let _ = sock.shutdown(Shutdown::Write);
        }
    });
    format!("http://127.0.0.1:{port}/article")
}

/// `tools/list` as this server publishes it, against the schemas the built-in tools declare.
#[test]
fn initialize_and_tools_list_over_http_lists_exactly_web_search_and_web_fetch() {
    let fx = Fixture::start("list", Arc::new(CurlFetcher::for_test("curl test")));
    let init = fx.post_json(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": { "name": "test", "version": "0" } }
    }));
    assert_eq!(init["id"], 1, "{init}");
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18", "{init}");
    assert!(
        init["result"]["capabilities"]["tools"].is_object(),
        "{init}"
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "letibot-mcp-web");

    // The client says it has applied `initialize`: a notification, answered with 202 and no body.
    let (status, text) = fx.post(
        Some(TOKEN),
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    assert_eq!(status, 202, "{text}");
    assert!(
        text.is_empty(),
        "a notification is answered with no body: {text:?}"
    );

    let listed = fx.post_json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let tools = listed["result"]["tools"].as_array().expect("tools");
    let mut names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["web_fetch", "web_search"], "{listed}");

    // The schemas are the built-in tools' own: same descriptions, same arguments, not a copy.
    let search = WebSearch::new(Arc::new(UnavailableSearch) as Arc<dyn SearchProvider>).schema();
    let fetch = WebFetch::new(Arc::new(CurlFetcher::for_test("curl test"))).schema();
    for (tool, builtin) in [
        (&tools[0], &search),
        (
            tools
                .iter()
                .find(|t| t["name"] == "web_fetch")
                .expect("web_fetch is listed"),
            &fetch,
        ),
    ] {
        assert_eq!(tool["description"], builtin.description, "{tool}");
        assert_eq!(tool["inputSchema"], builtin.parameters, "{tool}");
    }
}

/// A bearer that is absent and one that is wrong are both 401, and no answer carries the token.
#[test]
fn a_call_without_a_token_or_with_a_wrong_one_is_401() {
    let fx = Fixture::start("auth", Arc::new(CurlFetcher::for_test("curl test")));
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });

    let (status, text) = fx.post(None, &request);
    assert_eq!(status, 401, "{text}");
    assert!(!text.contains(TOKEN), "the answer leaks the token: {text}");

    let (status, text) = fx.post(Some("not-the-token"), &request);
    assert_eq!(status, 401, "{text}");
    assert!(!text.contains(TOKEN), "the answer leaks the token: {text}");

    // A prefix of the token is not the token either.
    let (status, _) = fx.post(Some(&TOKEN[..8]), &request);
    assert_eq!(status, 401);

    // And with the real bearer the same request is answered.
    let (status, _) = fx.post(Some(TOKEN), &request);
    assert_eq!(status, 200);
}

/// `web_fetch` against a loopback page answers its readable text, in a normal (not error) result.
#[test]
fn web_fetch_reads_a_local_page_and_answers_its_text() {
    let fx = Fixture::start("fetch", Arc::new(CurlFetcher::for_test("curl test")));
    let article = "The actual article content".repeat(20);
    let url = standin(format!(
        "<html><head><title>Test Article</title></head><body>\
         <nav>SiteNavJunk Home Archives Contact</nav>\
         <article><h1>The Title</h1><p>{article}</p><p>Second paragraph.</p></article>\
         <footer>SiteFooterJunk</footer></body></html>"
    ));
    let answer = fx.post_json(&json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": { "name": "web_fetch", "arguments": { "url": url } }
    }));
    assert_eq!(answer["id"], 7, "{answer}");
    let result = &answer["result"];
    assert_eq!(result["isError"], false, "{answer}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("The actual article content"), "{text}");
    assert!(
        !text.contains("SiteNavJunk"),
        "the chrome is not the page: {text}"
    );
    assert!(text.contains(&url), "the source is named: {text}");
}

/// A tool whose provider is not configured answers with the provider's name and how to configure
/// it, as a tool result and not a broken connection.
#[test]
fn a_tool_with_no_provider_answers_with_the_unconfigured_provider() {
    let fx = Fixture::start("missing", Arc::new(CurlFetcher::for_test("curl test")));
    let answer = fx.post_json(&json!({
        "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": { "name": "web_search", "arguments": { "query": "ledger" } }
    }));
    assert_eq!(answer["id"], 5, "{answer}");
    let result = &answer["result"];
    assert_eq!(result["isError"], true, "{result}");
    let said = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(said.contains("not configured"), "{said}");
    for provider in ["brave", "deepseek"] {
        assert!(
            said.contains(provider),
            "names the provider ({provider}): {said}"
        );
    }
    assert!(
        said.contains("providers.toml"),
        "says where a key goes: {said}"
    );
}

/// A GET is not how this server talks: it offers no server-initiated stream, and says so rather
/// than holding the socket.
#[test]
fn a_get_on_mcp_is_refused_rather_than_held_open() {
    let fx = Fixture::start("get", Arc::new(CurlFetcher::for_test("curl test")));
    let auth = format!("Bearer {TOKEN}");
    let (status, _) = exchange(
        fx.addr,
        "GET",
        "/mcp",
        &[("Accept", "text/event-stream"), ("Authorization", &auth)],
        None,
    );
    assert_eq!(status, 405);
}
