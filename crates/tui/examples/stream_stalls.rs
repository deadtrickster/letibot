//! Replay recorded token arrivals and count the stalls a reader sees, unpaced and paced.
//!
//! usage: cargo run -p letibot-tui --example stream_stalls -- FILE.jsonl...
//! Each line: `{"t_ms": <ms since request>, "text": <chars>, "reasoning": <chars>}`.

use letibot_tui::stream_pace::{Channel, Pacer, stalls_per_minute};

/// The head's loop pace without pacing: a frame is read at most this often.
const OLD_TICK_MS: u64 = 100;
const STALL_MS: u64 = 150;

fn main() {
    for path in std::env::args().skip(1) {
        let arrivals = load(&path);
        if arrivals.len() < 2 {
            eprintln!("{path}: too few chunks");
            continue;
        }
        println!("== {path}: {} chunks", arrivals.len());
        let raw: Vec<u64> = arrivals.iter().map(|a| a.0).collect();
        report("wire (every chunk drawn on arrival)", &raw, None);
        let old = quantised(&arrivals, OLD_TICK_MS);
        report("head before (100 ms read pace)", &old, None);
        let (paced, delays) = paced(&arrivals);
        report("head after (paced, 25 ms beat)", &paced, Some(&delays));
    }
}

fn load(path: &str) -> Vec<(u64, usize)> {
    let body = std::fs::read_to_string(path).expect("read recording");
    body.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .map(|v| {
            let t = v["t_ms"].as_f64().unwrap_or(0.0).round() as u64;
            let n = v["text"].as_u64().unwrap_or(0) + v["reasoning"].as_u64().unwrap_or(0);
            (t, n as usize)
        })
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// The times a head ticking every `tick` ms draws something new.
fn quantised(arrivals: &[(u64, usize)], tick: u64) -> Vec<u64> {
    let mut out: Vec<u64> = arrivals.iter().map(|a| a.0.div_ceil(tick) * tick).collect();
    out.dedup();
    out
}

/// The paced head: update times, and each char's delay from arrival to screen in ms.
fn paced(arrivals: &[(u64, usize)]) -> (Vec<u64>, Vec<u64>) {
    let mut p = Pacer::new();
    let mut shown_at = Vec::new();
    let mut arrived_at: Vec<u64> = Vec::new();
    let mut delays = Vec::new();
    let mut shown = 0usize;
    let mut i = 0;
    let mut now = arrivals[0].0;
    let mut tick =
        |now: u64, out: Vec<(Channel, String)>, shown: &mut usize, arrived_at: &[u64]| {
            let n: usize = out.iter().map(|(_, s)| s.chars().count()).sum();
            delays.extend(arrived_at[*shown..*shown + n].iter().map(|t| now - t));
            *shown += n;
            n > 0
        };
    loop {
        let mut changed = false;
        while i < arrivals.len() && arrivals[i].0 <= now {
            let (t, n) = arrivals[i];
            arrived_at.extend(std::iter::repeat_n(t, n));
            let out = p.push(now, Channel::Text, &"x".repeat(n));
            changed |= tick(now, out, &mut shown, &arrived_at);
            i += 1;
        }
        let out = p.release(now);
        changed |= tick(now, out, &mut shown, &arrived_at);
        if i >= arrivals.len() {
            // The turn's end is right behind its last token, and it flushes.
            let out = p.flush();
            changed |= tick(now, out, &mut shown, &arrived_at);
        }
        if changed {
            shown_at.push(now);
        }
        if i >= arrivals.len() {
            break;
        }
        // The loop comes back at the pacer's beat while it holds text, else at the old pace or
        // on the next arrival, whichever is first.
        let beat = p.wait_ms(now).unwrap_or(OLD_TICK_MS);
        now += beat;
    }
    (shown_at, delays)
}

fn report(what: &str, updates: &[u64], delays: Option<&[u64]>) {
    let (n, per_min) = stalls_per_minute(updates, STALL_MS);
    let max_gap = updates.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0);
    let mut line =
        format!("  {what:<40} stalls>150ms {n:>4} ({per_min:>5.1}/min)  max gap {max_gap:>5} ms");
    if let Some(d) = delays {
        let mut d = d.to_vec();
        d.sort_unstable();
        let q = |p: f64| d[((d.len() - 1) as f64 * p) as usize];
        line.push_str(&format!(
            "  added delay p50 {} ms p95 {} ms max {} ms",
            q(0.5),
            q(0.95),
            q(1.0)
        ));
    }
    println!("{line}");
}
