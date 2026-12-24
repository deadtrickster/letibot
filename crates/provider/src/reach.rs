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
}
