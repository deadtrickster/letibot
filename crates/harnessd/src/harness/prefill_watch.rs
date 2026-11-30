//! Prefill progress for a provider served on this box. A loopback server that publishes
//! `GET /metrics.json` with prefill gauges (sushi does) is read while the round waits for its first
//! token, and each reading goes out as the `PromptProgress` the local llama path sends.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::{PromptProgress, SessionEvent};

/// One reading of the server's prefill gauges, or `None` when nothing is prefilling.
pub(crate) fn reading(metrics: &serde_json::Value) -> Option<(u64, u64)> {
    let g = metrics.get("gauges")?;
    let n = |k: &str| g.get(k).and_then(|v| v.as_u64());
    if n("requests_prefilling")? == 0 {
        return None;
    }
    let total = n("prefill_tokens_expected")?;
    (total > 0).then(|| (n("prefill_tokens_live").unwrap_or(0).min(total), total))
}

/// The authority's host and port when it is this box, since only a server here is read.
pub(crate) fn loopback(authority: &str) -> Option<letibot_http::Endpoint> {
    let ep = letibot_http::Endpoint::parse(authority).ok()?;
    let host = ep.host.trim_start_matches('[').trim_end_matches(']');
    matches!(host, "127.0.0.1" | "localhost" | "::1").then_some(ep)
}

pub(crate) struct PrefillWatch {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PrefillWatch {
    /// `turn` is filled by the sink when the round starts; `spoke` is set by it on the first delta.
    /// A reading also sets `spoke`, so the silence watch does not call a visible prefill a stall.
    pub(crate) fn start(
        hub: Arc<Hub>,
        authority: Option<String>,
        turn: Arc<Mutex<Option<String>>>,
        spoke: Arc<AtomicBool>,
        every: Duration,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let Some(ep) = authority.as_deref().and_then(loopback) else {
            return PrefillWatch { stop, handle: None };
        };
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let started = Instant::now();
            let mut last = None;
            let mut ep = ep;
            ep.read_timeout = Duration::from_secs(2);
            ep.connect_timeout = Duration::from_millis(500);
            while !flag.load(Ordering::SeqCst) {
                // Any failure ends the watch: a server without the endpoint answers 404 once.
                let Ok(body) = letibot_http::get(&ep, "/metrics.json") else {
                    return;
                };
                let Ok(text) = body.read_to_string() else {
                    return;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                    return;
                };
                let id = turn.lock().ok().and_then(|t| t.clone());
                if let (Some((processed, total)), Some(turn_id)) = (reading(&v), id)
                    && last != Some(processed)
                {
                    last = Some(processed);
                    spoke.store(true, Ordering::SeqCst);
                    hub.publish(SessionEvent::PromptProgress {
                        turn_id,
                        progress: PromptProgress {
                            total,
                            cache: 0,
                            processed,
                            time_ms: started.elapsed().as_millis() as u64,
                        },
                    });
                }
                std::thread::sleep(every);
            }
        });
        PrefillWatch {
            stop,
            handle: Some(handle),
        }
    }

    pub(crate) fn finish(self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_is_taken_only_while_a_request_prefills() {
        let at = |prefilling: u64, live: u64, expected: u64| {
            serde_json::json!({"gauges": {
                "requests_prefilling": prefilling,
                "prefill_tokens_live": live,
                "prefill_tokens_expected": expected,
            }})
        };
        assert_eq!(reading(&at(1, 50176, 104727)), Some((50176, 104727)));
        assert_eq!(reading(&at(0, 50176, 104727)), None);
        assert_eq!(reading(&at(1, 0, 0)), None);
        assert_eq!(reading(&at(1, 9, 5)), Some((5, 5)));
        assert_eq!(reading(&serde_json::json!({"counters": {}})), None);
    }

    #[test]
    fn only_a_server_on_this_box_is_read() {
        assert!(loopback("127.0.0.1:12345").is_some());
        assert!(loopback("localhost:8080").is_some());
        assert!(loopback("api.deepseek.com:443").is_none());
        assert!(loopback("api.deepseek.com").is_none());
    }
}
