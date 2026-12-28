//! The folded thinking block's one live line, on a stream that alternates short and long lines:
//! short lines with a successor already held are passed over, the row never goes blank, a shown
//! line stays its dwell, and the burst's last line is shown whatever its length.

use super::*;
use crate::think_preview::{DWELL_MS, short_below};

const W: usize = 100;

fn paced_app() -> App {
    let mut a = app();
    a.stream_smoothing = true;
    a.session_id = "s".into();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env_at(
        1,
        1_000,
        testing::turn_started("t1"),
    )));
    a
}

/// The row under the fold's header: the one live line, rail and step taken off.
fn preview(a: &mut App) -> Option<String> {
    let rows = a.screen(W, 30);
    let at = rows
        .iter()
        .position(|r| r.contains("Thinking") && r.contains("ctrl-r"))?;
    let row = rows.get(at + 1)?;
    Some(row.trim().trim_start_matches('┃').trim().to_string())
}

fn thinking() -> String {
    let mut s = String::new();
    for i in 0..12 {
        s.push_str(&format!(
            "long line {i} of the model working through what the display does\n"
        ));
        s.push_str(["Hmm.", "Wait.", "OK so."][i % 3]);
        s.push('\n');
    }
    s.push_str("Done.");
    s
}

#[test]
fn the_folded_preview_skips_short_lines_never_blanks_and_dwells() {
    let mut a = paced_app();
    let text = thinking();
    let chunks: Vec<String> = text
        .chars()
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect())
        .collect();
    // Shown lines, each with when it first appeared. A line growing is the same line.
    let mut seq: Vec<(u64, String)> = Vec::new();
    let mut blank_frames = 0;
    let mut t = 1_000;
    let mut seq_no = 2;
    let mut next = 0;
    let end = 1_000 + chunks.len() as u64 * 20 + 4_000;
    while t < end {
        // One chunk per tick, so the preview is driven as a live stream is.
        if next < chunks.len() {
            a.apply(ServerFrame::Event(env_at(
                seq_no,
                t,
                testing::reasoning("t1", &chunks[next]),
            )));
            seq_no += 1;
            next += 1;
        }
        a.tick(t);
        let Some(line) = preview(&mut a) else {
            t += 20;
            continue;
        };
        if line.is_empty() {
            blank_frames += 1;
        } else if !seq
            .last()
            .is_some_and(|(_, l)| line.starts_with(l.as_str()))
        {
            seq.push((t, line));
        } else if let Some(last) = seq.last_mut() {
            last.1 = line;
        }
        t += 20;
    }
    let short = short_below(crate::ui::transcript::reasoning::reasoning_body_width(W));
    assert_eq!(blank_frames, 0, "the preview went blank: {seq:#?}");
    let (last_t, last) = seq.last().cloned().expect("something was shown");
    assert_eq!(last, "Done.", "the burst's last line is shown: {seq:#?}");
    let body = &seq[..seq.len() - 1];
    let shorts: Vec<_> = body
        .iter()
        .filter(|(_, l)| l.chars().count() < short)
        .collect();
    assert!(
        shorts.is_empty(),
        "short lines shown with a successor held: {shorts:#?}"
    );
    for w in seq.windows(2) {
        assert!(
            w[1].0 - w[0].0 >= DWELL_MS,
            "{:?} stayed {} ms, under the dwell: {seq:#?}",
            w[0].1,
            w[1].0 - w[0].0
        );
    }
    assert!(last_t < end, "the last line arrived in time");
    // The count is every line, the skipped ones included.
    let rows = a.screen(W, 30).join("\n");
    assert!(rows.contains("25 lines"), "the count moved:\n{rows}");
}
