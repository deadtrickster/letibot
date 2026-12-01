//! Prefill progress for a self-hosted provider (`hosting = "self"`). A server that publishes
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

pub(crate) struct PrefillWatch {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PrefillWatch {
    /// `turn` is filled by the sink when the round starts; `spoke` is set by it on the first delta.
    /// A reading also sets `spoke`, so the silence watch does not call a visible prefill a stall.
    /// `streamed` is the sink's alone: once the round streams, the server's gauges are another
    /// request's, so the watch says 100% and stops.
    pub(crate) fn start(
        hub: Arc<Hub>,
        authority: Option<String>,
        turn: Arc<Mutex<Option<String>>>,
        spoke: Arc<AtomicBool>,
        streamed: Arc<AtomicBool>,
        every: Duration,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let Some(mut ep) = authority
            .as_deref()
            .and_then(|a| letibot_http::Endpoint::parse(a).ok())
        else {
            return PrefillWatch { stop, handle: None };
        };
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let started = Instant::now();
            let mut last: Option<(u64, u64)> = None;
            let publish = |processed: u64, total: u64| {
                let Some(turn_id) = turn.lock().ok().and_then(|t| t.clone()) else {
                    return;
                };
                hub.publish(SessionEvent::PromptProgress {
                    turn_id,
                    progress: PromptProgress {
                        total,
                        cache: 0,
                        processed,
                        time_ms: started.elapsed().as_millis() as u64,
                    },
                });
            };
            // The local path's last frame is processed == total, which is what takes the bar down.
            let done = |last: Option<(u64, u64)>| {
                if let Some((processed, total)) = last
                    && processed < total
                {
                    publish(total, total);
                }
            };
            ep.read_timeout = Duration::from_secs(2);
            ep.connect_timeout = Duration::from_millis(500);
            while !flag.load(Ordering::SeqCst) {
                if streamed.load(Ordering::SeqCst) {
                    return done(last);
                }
                // Any failure ends the watch: a server without the endpoint answers 404 once.
                let Ok(body) = letibot_http::get(&ep, "/metrics.json") else {
                    return done(last);
                };
                let Ok(text) = body.read_to_string() else {
                    return done(last);
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                    return done(last);
                };
                match reading(&v) {
                    Some(now) if last != Some(now) => {
                        last = Some(now);
                        spoke.store(true, Ordering::SeqCst);
                        publish(now.0, now.1);
                    }
                    Some(_) => {}
                    None if last.is_some() => return done(last),
                    None => {}
                }
                std::thread::sleep(every);
            }
            done(last);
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

    /// A fake server answering each `GET` with the next body, then 404.
    fn serve(bodies: Vec<serde_json::Value>) -> String {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let mut bodies = bodies.into_iter();
            for c in l.incoming() {
                let Ok(mut c) = c else { return };
                let mut buf = [0u8; 2048];
                let _ = c.read(&mut buf);
                let reply = match bodies.next() {
                    Some(b) => {
                        let b = b.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                            b.len()
                        )
                    }
                    None => {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .into()
                    }
                };
                let _ = c.write_all(reply.as_bytes());
            }
        });
        at
    }

    fn gauges(prefilling: u64, live: u64, expected: u64) -> serde_json::Value {
        serde_json::json!({"gauges": {
            "requests_prefilling": prefilling,
            "prefill_tokens_live": live,
            "prefill_tokens_expected": expected,
        }})
    }

    fn progress(hub: &Hub) -> Vec<(u64, u64)> {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::PromptProgress { progress, .. } => {
                    Some((progress.processed, progress.total))
                }
                _ => None,
            })
            .collect()
    }

    fn watch(at: String, streamed: Arc<AtomicBool>) -> (Arc<Hub>, PrefillWatch) {
        let hub = Hub::new("s-prefill");
        let turn = Arc::new(Mutex::new(Some("t1".to_string())));
        let w = PrefillWatch::start(
            hub.clone(),
            Some(at),
            turn,
            Arc::new(AtomicBool::new(false)),
            streamed,
            Duration::from_millis(10),
        );
        (hub, w)
    }

    #[test]
    fn a_prefill_that_ends_short_of_its_total_is_said_done() {
        let at = serve(vec![
            gauges(1, 1024, 4000),
            gauges(1, 3072, 4000),
            gauges(0, 0, 0),
            gauges(1, 50, 9000),
        ]);
        let (hub, w) = watch(at, Arc::new(AtomicBool::new(false)));
        std::thread::sleep(Duration::from_millis(300));
        w.finish();
        assert_eq!(
            progress(&hub),
            vec![(1024, 4000), (3072, 4000), (4000, 4000)],
            "the last frame says done, and another request's prefill after it is not read"
        );
    }

    #[test]
    fn the_first_delta_ends_the_watch_at_its_total() {
        let streamed = Arc::new(AtomicBool::new(false));
        let at = serve((0..100).map(|i| gauges(1, 100 + i, 4000)).collect());
        let (hub, w) = watch(at, streamed.clone());
        std::thread::sleep(Duration::from_millis(60));
        streamed.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        let seen = progress(&hub);
        w.finish();
        assert_eq!(seen.last(), Some(&(4000, 4000)), "{seen:?}");
        assert_eq!(
            progress(&hub).len(),
            seen.len(),
            "nothing after the stream began"
        );
    }
}
