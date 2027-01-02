//! The `screen` tool through a seated runtime: a program on a pty, keys in, rows and styles out,
//! a picture of the right size, and a stop that ends the process.

use letibot_tools::builtins::screen::{CELL_H, CELL_W, ScreenTool};
use letibot_tools::testing::{Harness, runner_harness, wait_for, wait_until};
use letibot_transcript::ToolOutcome;

fn seat() -> Option<Harness> {
    let mut h = match runner_harness() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("screen: no process host here, nothing measured: {e}");
            letibot_tokencore::apparatus::absent("a process host this user may use");
            return None;
        }
    };
    h.rt.registry.register(Box::new(ScreenTool::new())).unwrap();
    Some(h)
}

fn call(h: &mut Harness, args: serde_json::Value) -> letibot_tools::ToolResult {
    h.call("screen", &args.to_string())
}

fn id_of(text: &str) -> u64 {
    text.split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("an id in {text}"))
}

#[test]
fn a_program_is_read_back_as_rows_and_a_style_map() {
    let Some(mut h) = seat() else { return };
    let start = call(
        &mut h,
        serde_json::json!({"action": "start", "cols": 40, "rows": 8,
            "cmd": "printf '\\033[1;31mhello\\033[0m world\\n'; sleep 20"}),
    );
    assert_eq!(start.outcome, ToolOutcome::Ok, "{}", start.payload);
    let id = id_of(&start.payload);
    let read = call(&mut h, serde_json::json!({"action": "read", "id": id}));
    assert!(read.payload.contains("hello world"), "{}", read.payload);
    assert!(read.payload.contains("40x8"), "{}", read.payload);
    assert!(
        read.payload.contains("r0 c0-4 bold fg=red"),
        "{}",
        read.payload
    );
    call(&mut h, serde_json::json!({"action": "stop", "id": id}));
}

#[test]
fn keys_reach_the_program() {
    let Some(mut h) = seat() else { return };
    let start = call(
        &mut h,
        serde_json::json!({"action": "start", "cols": 40, "rows": 6,
            "cmd": "read x; echo got:$x; sleep 20"}),
    );
    let id = id_of(&start.payload);
    let sent = call(
        &mut h,
        serde_json::json!({"action": "keys", "id": id, "keys": "abc<Enter>"}),
    );
    assert_eq!(sent.outcome, ToolOutcome::Ok, "{}", sent.payload);
    let read = call(&mut h, serde_json::json!({"action": "read", "id": id}));
    assert!(read.payload.contains("got:abc"), "{}", read.payload);
    let bad = call(
        &mut h,
        serde_json::json!({"action": "keys", "id": id, "keys": "<Nope>"}),
    );
    assert!(matches!(bad.outcome, ToolOutcome::Failed { .. }));
    let click = call(
        &mut h,
        serde_json::json!({"action": "mouse", "id": id, "x": 1, "y": 1}),
    );
    assert!(
        click.payload.contains("mouse reporting"),
        "{}",
        click.payload
    );
    call(&mut h, serde_json::json!({"action": "stop", "id": id}));
}

#[test]
fn a_shot_is_a_png_of_the_screen_size() {
    let Some(mut h) = seat() else { return };
    let start = call(
        &mut h,
        serde_json::json!({"action": "start", "cols": 30, "rows": 5,
            "cmd": "printf 'pixels'; sleep 20"}),
    );
    let id = id_of(&start.payload);
    let shot = call(&mut h, serde_json::json!({"action": "shot", "id": id}));
    let media = shot.media.expect("a picture");
    assert_eq!(media.mime, "image/png");
    assert_eq!(
        (media.width, media.height),
        (Some((30 * CELL_W) as u32), Some((5 * CELL_H) as u32))
    );
    assert!(shot.payload.contains("`read`"), "{}", shot.payload);
    call(&mut h, serde_json::json!({"action": "stop", "id": id}));
}

#[test]
fn stop_ends_the_process() {
    let Some(mut h) = seat() else { return };
    let pidfile = h.root().join("screen.pid");
    let cmd = format!("echo $$ > {}; exec sleep 60", pidfile.display());
    let start = call(&mut h, serde_json::json!({"action": "start", "cmd": cmd}));
    let id = id_of(&start.payload);
    let pid: i32 = wait_for("the program's pid file", || {
        std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|s| s.trim().parse().ok())
    });
    assert!(pid > 0, "the program never wrote its pid");
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "it runs before stop");
    let stop = call(&mut h, serde_json::json!({"action": "stop", "id": id}));
    assert_eq!(stop.outcome, ToolOutcome::Ok, "{}", stop.payload);
    wait_until(
        "the screen's program to go",
        || unsafe { libc::kill(pid, 0) } != 0,
    );
}

/// A started program is one of the SESSION's commands, tmux included: `screen start` builds its own
/// environment list and `exec/term.rs` clears the child's before it applies it, so a bare `tmux` in
/// a screen would otherwise resolve the operator's socket. The pairs come from the host, read the
/// same way a `bash` call's do.
#[test]
fn a_started_program_receives_the_sessions_own_tmux_socket() {
    let Some(mut h) = seat() else { return };
    let host = h
        .processes
        .clone()
        .expect("the seated harness has a process host");
    let base = letibot_tools::exec::tmux::own_server(
        &h.root().join("s-screen").join("tmp").join("spill"),
        None,
    );
    host.set_tmux_env(base.clone());
    let mine = base[0].1.clone();

    let start = call(
        &mut h,
        serde_json::json!({"action": "start", "cols": 100, "rows": 6,
            "cmd": "printf 'tmux=[%s] client=[%s]' \"$TMUX_TMPDIR\" \"${TMUX-unset}\"; sleep 20"}),
    );
    assert_eq!(start.outcome, ToolOutcome::Ok, "{}", start.payload);
    let id = id_of(&start.payload);
    let read = call(&mut h, serde_json::json!({"action": "read", "id": id}));
    assert!(
        read.payload.contains(&format!("tmux=[{mine}]")),
        "the program was not handed the session's socket: {}",
        read.payload
    );
    assert!(
        read.payload.contains("client=[unset]"),
        "and `TMUX` must not cross into it: {}",
        read.payload
    );
    call(&mut h, serde_json::json!({"action": "stop", "id": id}));
}

#[test]
fn the_description_is_inside_the_budget_and_lints_clean() {
    let schema = ScreenTool::new();
    let s = letibot_tools::runtime::Tool::schema(&schema);
    assert!(s.description.len() < 800, "{} bytes", s.description.len());
    assert_eq!(
        letibot_tools::schema::lint_description(&s.description),
        vec![]
    );
    // The screen is the agent's own pty, not the operator's view: a dashboard built there is one
    // nobody else can see.
    for clause in [
        "private to you",
        "operator does not see it",
        "`plugin` pane",
    ] {
        assert!(
            s.description.contains(clause),
            "the description never says `{clause}`: {}",
            s.description
        );
    }
}

#[test]
fn the_skill_is_built_in_and_offered_to_every_seat() {
    let skills = letibot_tools::builtins::skill::SkillRegistry::built_in();
    let skill = skills
        .iter()
        .find(|s| s.name == "screen")
        .expect("built in");
    let seat = std::collections::BTreeSet::new();
    assert!(skill.unmet(&seat).is_none());
}

/// Launching a browser can raise windows on the operator's screen, so these tests run only when
/// asked: `LETIBOT_TEST_CHROME=1`.
fn has_chrome() -> bool {
    let installed = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
    .iter()
    .any(|p| std::path::Path::new(p).exists())
        || [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ]
        .iter()
        .any(|n| {
            std::process::Command::new("sh")
                .args(["-c", &format!("command -v {n}")])
                .output()
                .is_ok_and(|o| o.status.success())
        });
    let here = std::env::var_os("LETIBOT_TEST_CHROME").is_some() && installed;
    letibot_tokencore::apparatus::present(
        "a Chrome or Chromium to launch headless (set LETIBOT_TEST_CHROME=1 to allow it)",
        here,
    )
    .is_some()
}

fn png_size(m: &letibot_transcript::media::Media) -> (u32, u32) {
    (m.width.unwrap(), m.height.unwrap())
}

#[test]
fn a_local_page_renders_to_a_png_of_the_requested_size_and_dom_gives_its_text() {
    if !has_chrome() {
        return;
    }
    let Some(mut h) = seat() else { return };
    h.write_file(
        "page.html",
        "<html><body style='margin:0'><h1>hello chrome</h1><p id=p>x</p>\
         <script>document.getElementById('p').textContent='js ran'</script></body></html>",
    );
    let url = format!("file://{}/page.html", h.root().display());
    let shot = call(
        &mut h,
        serde_json::json!({"action": "web", "url": url, "width": 640, "height": 360}),
    );
    assert_eq!(shot.outcome, ToolOutcome::Ok, "{}", shot.payload);
    assert_eq!(png_size(&shot.media.expect("a picture")), (640, 360));
    let dom = call(&mut h, serde_json::json!({"action": "dom", "url": url}));
    assert_eq!(dom.outcome, ToolOutcome::Ok, "{}", dom.payload);
    assert!(dom.payload.contains("hello chrome"), "{}", dom.payload);
    assert!(dom.payload.contains("js ran"), "{}", dom.payload);
    let bad = call(
        &mut h,
        serde_json::json!({"action": "web", "url": "javascript:alert(1)"}),
    );
    assert!(matches!(bad.outcome, ToolOutcome::Failed { .. }));
}

#[test]
fn a_page_served_by_a_session_job_renders() {
    if !has_chrome() {
        return;
    }
    let Some(mut h) = seat() else { return };
    h.write_file(
        "index.html",
        "<html><body><h1>from a job</h1></body></html>",
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let started = h.call(
        "bash",
        &serde_json::json!({
            "command": format!("python3 -m http.server {port} --bind 127.0.0.1"),
            "background": true
        })
        .to_string(),
    );
    assert!(
        !matches!(started.outcome, ToolOutcome::Failed { .. }),
        "{}",
        started.payload
    );
    wait_until("the server to answer on its port", || {
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    let url = format!("http://127.0.0.1:{port}/index.html");
    let shot = call(
        &mut h,
        serde_json::json!({"action": "web", "url": url, "width": 500, "height": 300}),
    );
    assert_eq!(shot.outcome, ToolOutcome::Ok, "{}", shot.payload);
    assert_eq!(png_size(&shot.media.expect("a picture")), (500, 300));
    let dom = call(&mut h, serde_json::json!({"action": "dom", "url": url}));
    assert!(dom.payload.contains("from a job"), "{}", dom.payload);
    if let Some(id) = started.payload.split('`').find(|s| s.starts_with('j')) {
        h.call("job_kill", &serde_json::json!({"job": id}).to_string());
    }
}
/// A Chrome that is installed here, without the `LETIBOT_TEST_CHROME` gate: `screen web` passes
/// `--headless=new`, so a laptop's browser raises no window.
fn chrome_installed() -> bool {
    [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
    .iter()
    .any(|p| std::path::Path::new(p).exists())
        || [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ]
        .iter()
        .any(|n| {
            std::process::Command::new("sh")
                .args(["-c", &format!("command -v {n}")])
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn chrome_or_skip() -> bool {
    letibot_tokencore::apparatus::present(
        "a Chrome or Chromium to launch headless (screen web)",
        chrome_installed(),
    )
    .is_some()
}

/// The settle pass is a `python3` program that runs where the browser runs. Without
/// it the tool falls back to the command-line passes, which cannot wait for a page
/// that fills itself in after load.
fn settle_installed() -> bool {
    std::process::Command::new("sh")
        .args(["-c", "command -v python3"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn settle_or_skip() -> bool {
    letibot_tokencore::apparatus::present(
        "a python3 for the settle pass (screen web)",
        settle_installed(),
    )
    .is_some()
}

/// A one-off local HTTP server on loopback, no external network: an HTML page, a JS-rendered
/// page, and an SSE endpoint that never closes until the test ends.
struct LocalServer {
    port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
    }
}

impl LocalServer {
    fn start() -> LocalServer {
        use std::io::{Read, Write};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = stop.clone();
        std::thread::spawn(move || {
            while !stop_for_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let stop = stop_for_thread.clone();
                        std::thread::spawn(move || {
                            let mut buf = [0u8; 2048];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            let req = String::from_utf8_lossy(&buf[..n]).to_string();
                            let path = req
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("/")
                                .split('?')
                                .next()
                                .unwrap_or("/")
                                .to_string();
                            let html = |body: &str| {
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                                     Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                )
                            };
                            let text = |body: &str| {
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\n\
                                     Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                )
                            };
                            let response = match path.as_str() {
                                "/sse.html" => html(
                                    "<html><head><title>Live Page</title></head><body>\
                                     <h1>live page body</h1><div id=out>before</div>\
                                     <script>document.getElementById('out').textContent=\
                                     'rendered by js'; const es = new EventSource('/events');\
                                     es.onmessage = function() {};</script></body></html>",
                                ),
                                // The page renders after a fetch it still has pending: the
                                // product's signal is that fetch draining and the document
                                // changing once, not a timer that a loaded box delays.
                                "/js.html" => html(
                                    "<html><head><title>JS Page</title></head><body>\
                                     <div id=root>loading</div><script>\
                                     fetch('/jsdata').then(function(r){return r.text();})\
                                     .then(function(t){document.getElementById('root')\
                                     .textContent=t;});</script></body></html>",
                                ),
                                "/jsdata" => text("js rendered content"),
                                // Starts empty: the first non-empty text node is the stream's.
                                "/stream.html" => html(
                                    "<html><head><title>Stream Page</title></head><body>\
                                     <div id=root></div><script>\
                                     const es = new EventSource('/events');\
                                     es.onmessage = function(e){document.getElementById('root')\
                                     .textContent='stream said ' + e.data;};</script>\
                                     </body></html>",
                                ),
                                _ => html("<html><body>not found</body></html>"),
                            };
                            if path == "/events" {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                                      Cache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n",
                                );
                                let _ = stream.flush();
                                while !stop.load(Ordering::Relaxed) {
                                    if stream.write_all(b"data: ping\n\n").is_err() {
                                        break;
                                    }
                                    let _ = stream.flush();
                                    std::thread::sleep(std::time::Duration::from_millis(100));
                                }
                            } else {
                                let _ = stream.write_all(response.as_bytes());
                                let _ = stream.flush();
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        LocalServer { port, stop }
    }
}

#[test]
fn web_captures_a_page_that_holds_an_sse_stream_open_within_the_settle_bound() {
    if !chrome_or_skip() {
        return;
    }
    let Some(mut h) = seat() else { return };
    let server = LocalServer::start();
    let url = format!("http://127.0.0.1:{}/sse.html", server.port);
    let shot = call(
        &mut h,
        serde_json::json!({"action": "web", "url": url, "width": 320, "height": 200, "wait_ms": 800}),
    );
    assert_eq!(shot.outcome, ToolOutcome::Ok, "{}", shot.payload);
    assert_eq!(png_size(&shot.media.expect("a picture")), (320, 200));
    assert!(shot.payload.contains("Live Page"), "{}", shot.payload);
    assert!(
        shot.payload.contains("live page body") || shot.payload.contains("rendered by js"),
        "{}",
        shot.payload
    );
    assert!(shot.payload.contains(&url), "{}", shot.payload);
    assert!(
        !shot.payload.contains("\nnote:"),
        "the stream page was given up on instead of settled: {}",
        shot.payload
    );
}

#[test]
fn web_gives_the_visible_text_of_a_js_rendered_page() {
    if !chrome_or_skip() || !settle_or_skip() {
        return;
    }
    let Some(mut h) = seat() else { return };
    let server = LocalServer::start();
    let url = format!("http://127.0.0.1:{}/js.html", server.port);
    let shot = call(
        &mut h,
        serde_json::json!({"action": "web", "url": url, "width": 320, "height": 200, "wait_ms": 600}),
    );
    assert_eq!(shot.outcome, ToolOutcome::Ok, "{}", shot.payload);
    assert!(shot.media.is_some(), "{}", shot.payload);
    assert!(shot.payload.contains("JS Page"), "{}", shot.payload);
    assert!(
        shot.payload.contains("js rendered content"),
        "the JS-rendered text is missing: {}",
        shot.payload
    );
    assert!(shot.payload.contains(&url), "{}", shot.payload);
    assert!(
        !shot.payload.contains("\nnote:"),
        "the page was given up on instead of settled: {}",
        shot.payload
    );
}

/// A page that fills its own text in from a live stream. The command line cannot wait for
/// this: with a connection still open its settled pass stalls on virtual time and writes
/// nothing, and its load-time pass paints before the first event has arrived. The settle
/// pass waits for the stream's first non-empty text node instead, then for unchanged frames.
#[test]
fn web_gives_the_text_a_live_stream_fills_in() {
    if !chrome_or_skip() || !settle_or_skip() {
        return;
    }
    let Some(mut h) = seat() else { return };
    let server = LocalServer::start();
    let url = format!("http://127.0.0.1:{}/stream.html", server.port);
    let shot = call(
        &mut h,
        serde_json::json!({"action": "web", "url": url, "width": 320, "height": 200, "wait_ms": 800}),
    );
    assert_eq!(shot.outcome, ToolOutcome::Ok, "{}", shot.payload);
    assert_eq!(png_size(&shot.media.expect("a picture")), (320, 200));
    assert!(shot.payload.contains("Stream Page"), "{}", shot.payload);
    assert!(
        shot.payload.contains("stream said ping"),
        "the page was captured before its stream had said anything: {}",
        shot.payload
    );
    assert!(
        !shot.payload.contains("\nnote:"),
        "the page was given up on instead of settled: {}",
        shot.payload
    );
}
