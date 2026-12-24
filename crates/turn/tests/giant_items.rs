//! R732: a history holding items many times the window's width still compacts. The fold clips every
//! body over `fold_item_ceiling(window)` to a stub before it plans, so the planner reads the clipped
//! sizes and neither plan refuses for room whatever the stored bodies were.

use letibot_transcript::{ToolCall, ToolOutcome, TranscriptItem};
use letibot_turn::evict::{BodyStore, clip_oversized};
use letibot_turn::{OverrunPlan, fold_item_ceiling, plan_cut, plan_rolling};
use std::collections::HashMap;
use std::sync::Mutex;

/// A store that keeps every body in memory and answers an id of its own.
#[derive(Default)]
struct Kept(Mutex<HashMap<String, Vec<u8>>>);

impl BodyStore for Kept {
    fn keep(&self, tool: &str, body: &[u8]) -> Option<String> {
        let id = format!("{tool}-{}-{}", body.len(), self.0.lock().unwrap().len());
        self.0.lock().unwrap().insert(id.clone(), body.to_vec());
        Some(id)
    }
}

/// A deterministic generator, so a failure names the seed that produced it.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn a_history(seed: u64, window: u64) -> Vec<TranscriptItem> {
    let mut rng = Rng(seed | 1);
    let mut items = Vec::new();
    for i in 0..(8 + rng.below(24)) {
        // One in four is a giant: up to a hundred windows wide, the measured case being 16 MB of a
        // 1M window. The rest are ordinary rows that together may also outgrow the window.
        let size = match rng.below(4) {
            0 => window as usize * (1 + rng.below(100) as usize),
            _ => 400 + rng.below(window / 2) as usize,
        };
        let id = format!("c-{i}");
        items.push(TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: id.clone(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            truncated: false,
        });
        items.push(TranscriptItem::ToolResult {
            call_id: id,
            name: "bash".into(),
            outcome: ToolOutcome::Ok,
            payload: "x".repeat(size),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        });
    }
    items
}

/// How many ledger tokens one item costs once clipped: the harness sizes a byte ledger in bytes.
fn cost(item: &TranscriptItem) -> u64 {
    match item {
        TranscriptItem::ToolResult { payload, .. } => payload.len() as u64,
        TranscriptItem::Assistant { tool_calls, .. } => {
            tool_calls.iter().map(|c| c.arguments.len() as u64).sum()
        }
        _ => 0,
    }
}

#[test]
fn a_history_with_items_a_hundred_windows_wide_always_compacts() {
    for window in [65_536u64, 131_072, 262_144] {
        let prefix = window / 16;
        for seed in 0..16u64 {
            let items = a_history(seed, window);
            let ceiling = fold_item_ceiling(window);
            let clipped = clip_oversized(&items, ceiling, &Kept::default());
            for (at, item) in clipped.items.iter().enumerate() {
                if let TranscriptItem::ToolResult { payload, .. } = item {
                    assert!(
                        payload.len() <= ceiling,
                        "window {window} seed {seed}: item {at} is {} byte(s) over the ceiling {ceiling}",
                        payload.len()
                    );
                }
            }
            let per_item: Vec<u64> = clipped.items.iter().map(cost).collect();
            assert!(
                matches!(plan_cut(&per_item, prefix, window), OverrunPlan::Cut { .. }),
                "window {window} seed {seed}: the clipped history must have a cut plan"
            );
            let rolling = plan_rolling(&clipped.items, &per_item, prefix, window)
                .unwrap_or_else(|| panic!("window {window} seed {seed}: no rolling plan"));
            assert!(
                rolling.reads_every_item(clipped.items.len()),
                "window {window} seed {seed}: the rolling plan must read every item"
            );
            assert!(
                rolling.n() <= clipped.items.len() as u64,
                "window {window} seed {seed}: every pass takes at least one group"
            );
        }
    }
}
