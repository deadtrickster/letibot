//! Reads the artifact server's list for reports that name a board row, for the boards this process
//! owns (`docs/design/board-links.md`). One thread per process; the wait sweep puts what it found on
//! the rows, so a server that is down costs a row nothing but time.

use std::time::Duration;

use letibot_http::{Endpoint, Request, send};
use letibot_tools::artifacts::{self, Feed, Found, Settings, feed, found_in};
use letibot_tools::builtins::todo::TodoBoard;

/// How often the list is read.
pub const EVERY: Duration = Duration::from_secs(60);

/// How long one read may sit without a byte.
const PATIENCE: Duration = Duration::from_secs(15);

/// Read `[artifacts]` and start the poll when it names a server. Called by a binary's own start
/// and never by a session's open, so a test process reads no box's file. `poll` is off for a
/// process that is over in seconds: it still builds a link from an artifact's id. `moved` runs when
/// the list did, for a process whose boards have no clock of their own to look on.
pub fn start(poll: bool, moved: impl Fn() + Send + 'static) {
    let settings = match Settings::load() {
        Ok(s) => s,
        Err(why) => {
            eprintln!("letibot: {why}; no report is linked to a row");
            return;
        }
    };
    artifacts::install(settings.clone());
    if !poll || settings.url.is_none() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("letibot-artifacts".into())
        .spawn(move || {
            let mut failing = false;
            loop {
                match read(&settings) {
                    Ok(found) => {
                        failing = false;
                        if feed().found(found) {
                            moved();
                        }
                    }
                    // Said once per outage: the next read is a minute away.
                    Err(why) if !failing => {
                        eprintln!("letibot: artifacts: {why}");
                        failing = true;
                    }
                    Err(_) => {}
                }
                std::thread::sleep(EVERY);
            }
        });
    if let Err(e) = spawned {
        eprintln!("letibot: artifacts: no thread to read the list on: {e}");
    }
}

/// One read of the list. `rows=1` asks a server that knows it for the linked artifacts only; one
/// that does not answers with every artifact, and the tags decide either way.
pub fn read(settings: &Settings) -> Result<Found, String> {
    let url = settings.url.as_deref().ok_or("no `url`")?;
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let (authority, prefix) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, String::new()),
    };
    let mut endpoint = match authority.contains(':') {
        true => Endpoint::parse(authority)?,
        false => Endpoint::new(authority, 80),
    };
    endpoint.read_timeout = PATIENCE;
    let token = match &settings.read_token_file {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .map_err(|e| format!("read_token_file {}: {e}", path.display()))?,
        ),
        None => None,
    };
    let bearer = token.map(|t| format!("Bearer {}", t.trim()));
    let headers: Vec<(&str, &str)> = bearer
        .iter()
        .map(|b| ("Authorization", b.as_str()))
        .collect();
    let path = format!("{prefix}/api/artifacts?rows=1");
    let body = send(&endpoint, Request::get(&path).with_headers(&headers))
        .and_then(|b| b.read_to_string())
        .map_err(|e| format!("{url}: {e}"))?;
    found_in(&body).map_err(|e| format!("{url}: {e}"))
}

/// What one board last took from the feed, so an unmoved list and an unmoved board cost a compare.
#[derive(Debug, Default)]
pub struct Linked {
    seen: Option<(u64, u64)>,
}

impl Linked {
    /// Put the feed's links on `board`'s rows. True when a row moved and the board is to be stored.
    pub fn take(&mut self, board: &TodoBoard) -> bool {
        self.take_from(feed(), board)
    }

    fn take_from(&mut self, feed: &Feed, board: &TodoBoard) -> bool {
        let (list, found) = feed.last();
        if found.is_empty() || self.seen == Some((list, board.version())) {
            return false;
        }
        let moved = board.link_rows(&found) > 0;
        self.seen = Some((list, board.version()));
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_tokencore::store::row_id;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;

    /// A server that answers one list per connection and keeps the request heads it was sent.
    fn server(body: String) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/artifacts", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = String::new();
                let mut lines = BufReader::new(stream.try_clone().unwrap());
                while lines.read_line(&mut head).unwrap() > 2 {}
                let _ = tx.send(head);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, rx)
    }

    /// The whole reverse direction: a report published with a row's tag is on that row, on the
    /// operator's half too, once, and the board moves only when it does.
    #[test]
    fn a_report_tagged_with_a_row_lands_on_that_row_once() {
        let body = serde_json::json!({"artifacts": [{
            "id": "tui-audit", "title": "TUI audit", "url": "https://c.example/a/tui-audit",
            "project": "letibot", "tags": ["weekly", format!("row:{}", row_id("audit the tui"))],
        }]})
        .to_string();
        let (url, heads) = server(body);
        let token = std::env::temp_dir().join(format!("letibot-artifacts-{}", std::process::id()));
        std::fs::write(&token, "not-a-real-one\n").unwrap();
        let found = read(&Settings {
            url: Some(url),
            public_url: None,
            read_token_file: Some(token.clone()),
        })
        .expect("the list reads");
        let _ = std::fs::remove_file(&token);
        let head = heads.recv().unwrap();
        assert!(
            head.starts_with("GET /artifacts/api/artifacts?rows=1 "),
            "{head}"
        );
        assert!(
            head.contains("Authorization: Bearer not-a-real-one\r\n"),
            "{head}"
        );

        let rows = serde_json::json!([
            {"content": "audit the tui", "status": "pending", "by": "operator"},
            {"content": "something else", "status": "pending"},
        ]);
        let board = Arc::new(TodoBoard::new(serde_json::from_value(rows).unwrap()));
        let feed = Feed::default();
        let mut linked = Linked::default();
        assert!(
            !linked.take_from(&feed, &board),
            "an empty feed moves nothing"
        );
        assert!(feed.found(found.clone()));
        assert!(linked.take_from(&feed, &board));
        let on = |content: &str| {
            let rows = board.snapshot();
            let row = rows.iter().find(|r| r.content == content).unwrap();
            row.links.iter().map(|l| l.url.clone()).collect::<Vec<_>>()
        };
        assert_eq!(on("audit the tui"), ["https://c.example/a/tui-audit"]);
        assert!(on("something else").is_empty());
        let version = board.version();
        assert!(!linked.take_from(&feed, &board));
        assert!(!feed.found(found), "the same list again rings nobody");
        assert!(!linked.take_from(&feed, &board));
        assert_eq!(
            board.version(),
            version,
            "a second read is not a second write"
        );
    }
}
