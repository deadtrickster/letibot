//! Whether a server we host accepts a connection, remembered per address for [`FRESH`], so the
//! model list's settings answer costs one connect per down box, not one per picker refresh.

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long an answer is believed.
const FRESH: Duration = Duration::from_secs(30);

/// How long one connect may take. LAN servers answer in a millisecond; a box that is off does not.
const WITHIN: Duration = Duration::from_millis(400);

fn cache() -> &'static Mutex<HashMap<String, (bool, Instant)>> {
    static CACHE: LazyLock<Mutex<HashMap<String, (bool, Instant)>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &CACHE
}

/// `host:port` of an http(s) URL, the scheme's port when none is written. `None` for anything else.
pub fn authority(url: &str) -> Option<String> {
    let (port, rest) = if let Some(r) = url.strip_prefix("http://") {
        (80, r)
    } else if let Some(r) = url.strip_prefix("https://") {
        (443, r)
    } else {
        (80, url)
    };
    let host = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    if host.is_empty() {
        return None;
    }
    let has_port = match host.rfind(':') {
        Some(i) => !host.ends_with(']') && host[i + 1..].bytes().all(|b| b.is_ascii_digit()),
        None => false,
    };
    Some(match has_port {
        true => host.to_string(),
        false => format!("{host}:{port}"),
    })
}

/// Whether something accepts a connection at `url`'s address. An address that cannot be read is
/// answered `true`: this is a check for a dead box, not a validator.
pub fn up(url: &str) -> bool {
    let Some(at) = authority(url) else {
        return true;
    };
    let now = Instant::now();
    if let Some((ok, when)) = cache().lock().unwrap_or_else(|e| e.into_inner()).get(&at)
        && now.duration_since(*when) < FRESH
    {
        return *ok;
    }
    let ok = at
        .to_socket_addrs()
        .map(|mut addrs| addrs.any(|a| TcpStream::connect_timeout(&a, WITHIN).is_ok()))
        .unwrap_or(false);
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(at, (ok, now));
    ok
}

/// [`up`] for several addresses at once, in their order: a list of down boxes costs one timeout,
/// not one each.
pub fn up_all(urls: &[String]) -> Vec<bool> {
    std::thread::scope(|s| {
        let asks: Vec<_> = urls.iter().map(|u| s.spawn(move || up(u))).collect();
        asks.into_iter().map(|h| h.join().unwrap_or(true)).collect()
    })
}

/// How long a health probe's connect and read may take: a door on this box answers in a
/// millisecond, and one that is down must not hold a turn's wait for minutes.
const PROBE_CONNECT: Duration = Duration::from_millis(800);
const PROBE_READ: Duration = Duration::from_secs(2);

/// Whether a door answers a cheap health probe right now: `/health` when the server has one
/// (llama.cpp answers 200 when ready and 503 while it loads), else `/v1/models` for an
/// OpenAI-shaped door that 404s `/health`. A scheme this tree's HTTP client cannot speak falls
/// back to a TCP connect.
pub fn answers_now(url: &str) -> bool {
    if !url.starts_with("http://") {
        return up(url);
    }
    let Some(at) = authority(url) else {
        return false;
    };
    let Ok(mut ep) = letibot_http::Endpoint::parse(&at) else {
        return false;
    };
    ep.connect_timeout = PROBE_CONNECT;
    ep.read_timeout = PROBE_READ;
    match letibot_http::get(&ep, "/health") {
        Ok(_) => true,
        // A door with no `/health` route answers 404; `/v1/models` is the door every
        // OpenAI-shaped server answers. Any other status is the server saying it is not ready.
        Err(letibot_http::HttpError::Status { code: 404, .. }) => {
            letibot_http::get(&ep, "/v1/models").is_ok()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authority_carries_the_schemes_port_when_none_is_written() {
        assert_eq!(
            authority("http://192.168.1.79:8084/v1/chat/completions").as_deref(),
            Some("192.168.1.79:8084")
        );
        assert_eq!(
            authority("https://api.example.com/v1").as_deref(),
            Some("api.example.com:443")
        );
        assert_eq!(
            authority("127.0.0.1:8090").as_deref(),
            Some("127.0.0.1:8090")
        );
        assert_eq!(authority("http://[::1]").as_deref(), Some("[::1]:80"));
    }

    #[test]
    fn a_listening_port_is_up_and_a_closed_one_is_down() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = format!("http://{}/v1", l.local_addr().unwrap());
        let closed = {
            let t = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/v1", t.local_addr().unwrap())
        };
        assert_eq!(up_all(&[open, closed]), vec![true, false]);
    }

    /// One server answering a status per route, on a thread: `(url, join)`.
    fn answering(routes: &'static [(&'static str, u16)]) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for s in l.incoming().take(routes.len()) {
                let Ok(mut s) = s else { continue };
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let code = routes
                    .iter()
                    .find(|(p, _)| *p == path)
                    .map(|(_, c)| *c)
                    .unwrap_or(404);
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 {code} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    )
                    .as_bytes(),
                );
                let _ = s.flush();
            }
        });
        (format!("http://127.0.0.1:{port}/v1/chat/completions"), h)
    }

    /// The probe asks `/health` first and `/v1/models` only when that route is missing; a door
    /// that answers neither 200 is still down.
    #[test]
    fn a_health_probe_answers_only_for_a_door_that_is_ready() {
        let (url, h) = answering(&[("/health", 200)]);
        assert!(answers_now(&url), "/health 200 is a door that is up");
        h.join().unwrap();

        let (url, h) = answering(&[("/health", 404), ("/v1/models", 200)]);
        assert!(
            answers_now(&url),
            "a door with no /health is asked for /v1/models"
        );
        h.join().unwrap();

        let (url, h) = answering(&[("/health", 503)]);
        assert!(!answers_now(&url), "503 is a server still loading");
        h.join().unwrap();

        let closed = {
            let t = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/v1", t.local_addr().unwrap())
        };
        assert!(!answers_now(&closed), "nothing listens there");
    }
}
