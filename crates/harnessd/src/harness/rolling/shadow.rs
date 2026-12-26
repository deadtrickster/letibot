//! The shadow lineage: a second delta chain on the session's door that holds the compacted
//! conversation's frozen segments. It is extended in a pause each time a chunk record is written,
//! so a swap sends only the facts item and the raw tail on the shadow's id and then makes that
//! link the session's live chain. A door with byte-prefix caching and no delta turns gets the
//! segments warmed instead; any other door gets nothing, as before.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::delta_turns::{self as dt, Chain, DeltaTurns, Turn};
use letibot_transcript::TranscriptItem;
use letibot_turn::chunks;

use super::super::Harness;
use super::{busy_doors, items_hash};

/// Where a session's shadow chain is kept, beside its live one.
pub(crate) const SHADOW_CHAIN_FILE: &str = "delta-chain-shadow.json";

/// How the session's door can hold a compacted prefix ahead of the swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Delta turns: the shadow is a chain of its own, and the swap sends the tail on it.
    Delta,
    /// Byte-prefix caching only: the segments are warmed, and the swap's turn reads them cached.
    Warm,
    /// A metered door, or no door: nothing is sent ahead.
    Off,
}

/// The shadow's state on the harness.
#[derive(Default)]
pub(crate) struct Shadow {
    /// How many leading segment items the shadow stands for, and their fingerprint, so a fold that
    /// rewrote the head is seen.
    covered: usize,
    covered_hash: String,
    running: Option<Run>,
    /// The door and mode a test runs the shadow on.
    pub(crate) door: Option<Arc<dyn MessagesBackend>>,
    pub(crate) mode: Option<Mode>,
    /// The shadow missed since the last swap and was dropped.
    dropped: bool,
}

struct Run {
    cancel: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<Result<(), String>>>>,
    covers: usize,
    hash: String,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// What the swap did with the shadow, for the swap row.
#[derive(Debug, Clone, Default)]
pub(crate) struct Swapped {
    /// `delta` (the live chain continues from the shadow), `warm`, `dropped` or `none`.
    pub kind: &'static str,
    /// How far the shadow trailed the live conversation at the swap, in door tokens.
    pub lag_tokens: u64,
}

impl Harness {
    pub(crate) fn shadow_chain_path(&self) -> std::path::PathBuf {
        self.cfg.daemon_logs().join(SHADOW_CHAIN_FILE)
    }

    fn shadow_chain(&self) -> Chain {
        Chain::at(self.shadow_chain_path())
    }

    /// Run the shadow on this door and mode instead of the session's provider.
    #[cfg(test)]
    pub(crate) fn shadow_set_door(&mut self, door: Arc<dyn MessagesBackend>, mode: Mode) {
        self.rolling.shadow.door = Some(door);
        self.rolling.shadow.mode = Some(mode);
    }

    pub(crate) fn shadow_mode(&self) -> Mode {
        if let Some(m) = self.rolling.shadow.mode {
            return m;
        }
        let Some(pc) = self.cfg.provider.as_ref() else {
            return Mode::Off;
        };
        let file = self.cfg.providers_file.as_deref();
        match (pc.self_hosted(file), pc.delta_turns(file)) {
            (true, true) => Mode::Delta,
            (true, false) => Mode::Warm,
            _ => Mode::Off,
        }
    }

    /// The shadow's door: the session's own, built as background work on the shadow chain, which
    /// drops itself on a miss instead of resending.
    fn shadow_door(&self) -> Option<Arc<dyn MessagesBackend>> {
        if let Some(d) = &self.rolling.shadow.door {
            return Some(d.clone());
        }
        let pc = self.cfg.provider.as_ref()?;
        let delta = DeltaTurns {
            chain: self.shadow_chain(),
            sink: Some(self.shadow_sink()),
            resend_on_miss: false,
        };
        let built = crate::harness::open::build_provider(
            pc,
            self.cfg.providers_file.as_deref(),
            crate::harness::open::provider_notes(&self.hub),
            self.cfg.deadlines_for(Some(pc)),
            self.cfg.effort.as_deref(),
            Some(crate::harness::open::provider_refusals(&self.cfg)),
            self.cfg.image_budget_for(Some(pc)),
            Some(self.cfg.session_id.as_str()),
            Some("compact"),
            letibot_provider::priority::Waiting::nobody(),
            Some(delta),
        )
        .ok()?;
        Some(Arc::from(built))
    }

    /// The items the shadow stands for: the transcript's frozen segments, then the written chunk
    /// records not yet swapped in, as the segment items a swap will carry.
    pub(crate) fn shadow_items(&self) -> Vec<TranscriptItem> {
        let (head, written, _) = self.stored_chunks();
        let mut items: Vec<TranscriptItem> = self.session.items[..head.segments].to_vec();
        items.extend(written.iter().map(|r| chunks::segment_item(&r.rendered)));
        items
    }

    /// The sink the shadow door's delta rows go to.
    pub(crate) fn shadow_sink(&self) -> dt::Sink {
        let session = self.cfg.session_id.clone();
        Arc::new(move |t: &Turn| crate::instruments::delta_turn(&session, t))
    }

    /// Whether the shadow trails the written records: the next piece a pause may run.
    pub(crate) fn shadow_behind(&self) -> bool {
        if self.shadow_mode() == Mode::Off || self.rolling.shadow.running.is_some() {
            return false;
        }
        let items = self.shadow_items();
        let s = &self.rolling.shadow;
        let still = s.covered <= items.len() && items_hash(&items[..s.covered]) == s.covered_hash;
        items.len() > if still { s.covered } else { 0 }
    }

    /// Extend the shadow by the records written since it last went out, off this thread.
    pub(crate) fn shadow_extend(&mut self) -> bool {
        if !self.shadow_behind() {
            return false;
        }
        let mode = self.shadow_mode();
        let Some(door) = self.shadow_door() else {
            return false;
        };
        let name = self.model_name();
        if !busy_doors()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone())
        {
            return false;
        }
        let items = self.shadow_items();
        // An extension never ends on the model's own message: the server would continue it.
        if matches!(items.last(), Some(TranscriptItem::Assistant { .. })) {
            return false;
        }
        let system = self.provider_system();
        let tools = self.prefix.tools_json.clone();
        let req_max = Some(cap(mode));
        let thinking = self.engine.thinking;
        let cancel = Arc::new(AtomicBool::new(false));
        let slot: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
        let (flag, out) = (cancel.clone(), slot.clone());
        let covers = items.len();
        let hash = items_hash(&items);
        std::thread::spawn(move || {
            let items = letibot_transcript::blob::hydrated(&items);
            let req = TurnRequest {
                system: &system,
                tools_json: &tools,
                items: &items,
                tail: &[],
                max_output_tokens: req_max,
                thinking,
                json: false,
            };
            let got = door.complete(&req, &mut |_| {
                if flag.load(Ordering::SeqCst) {
                    StreamFlow::Stop
                } else {
                    StreamFlow::Continue
                }
            });
            busy_doors()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&name);
            let answer = match got {
                _ if flag.load(Ordering::SeqCst) => Err("cancelled".to_string()),
                Ok(_) => Ok(()),
                Err(e) => Err(e.to_string()),
            };
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
        });
        self.rolling.shadow.running = Some(Run {
            cancel,
            slot,
            covers,
            hash,
        });
        true
    }

    /// Take in a shadow extension that finished.
    pub(crate) fn shadow_collect(&mut self) {
        let done = self
            .rolling
            .shadow
            .running
            .as_ref()
            .and_then(|r| r.slot.lock().unwrap_or_else(|e| e.into_inner()).take());
        let Some(done) = done else {
            return;
        };
        let Some(run) = self.rolling.shadow.running.take() else {
            return;
        };
        match done {
            Ok(()) => {
                self.rolling.shadow.covered = run.covers;
                self.rolling.shadow.covered_hash = run.hash.clone();
            }
            Err(e) if e == "cancelled" => {}
            Err(e) => {
                // A miss already dropped the chain; any other failure leaves it unknown.
                self.shadow_chain().forget();
                self.rolling.shadow.covered = 0;
                self.rolling.shadow.covered_hash.clear();
                self.rolling.shadow.dropped = true;
                eprintln!(
                    "  {}: the shadow lineage is dropped: {e}",
                    self.cfg.session_id
                );
            }
        }
    }

    /// A turn is starting: a shadow extension in flight is stopped and covers nothing.
    pub(crate) fn shadow_turn_starts(&mut self) {
        self.rolling.shadow.running = None;
    }

    /// Whether a shadow extension is in flight.
    pub(crate) fn shadow_running_now(&self) -> bool {
        self.rolling.shadow.running.is_some()
    }

    /// Wait for a shadow extension in flight and take it in.
    #[cfg(test)]
    pub(crate) fn shadow_wait(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while self
            .rolling
            .shadow
            .running
            .as_ref()
            .is_some_and(|r| r.slot.lock().unwrap_or_else(|e| e.into_inner()).is_none())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        self.shadow_collect();
    }

    /// The swap has forked onto the composed base. On a delta door with a shadow that holds this
    /// base's segments, the live chain becomes the shadow's link: the next turn is a delta on the
    /// shadow's id carrying the facts item, the raw tail and its own message, so only those are
    /// prefilled. The shadow keeps the same link and goes on from it.
    pub(crate) fn shadow_swap(&mut self) -> Swapped {
        self.shadow_collect();
        self.rolling.shadow.running = None;
        let mode = self.shadow_mode();
        let items = self.session.items.clone();
        let sizes = self.fold_sizes(&items);
        let covered = match self.rolling.shadow.covered {
            n if n <= items.len()
                && items_hash(&items[..n]) == self.rolling.shadow.covered_hash =>
            {
                n
            }
            _ => 0,
        };
        let lag = self.ledger_to_door(sizes[covered..].iter().sum());
        let dropped = std::mem::take(&mut self.rolling.shadow.dropped);
        let kind = |k| Swapped {
            kind: k,
            lag_tokens: lag,
        };
        match mode {
            Mode::Off => return kind("none"),
            Mode::Warm => return kind(if covered > 0 { "warm" } else { "none" }),
            Mode::Delta => {}
        }
        let Some(link) = self.shadow_chain().load().filter(|_| covered > 0) else {
            return kind(if dropped { "dropped" } else { "none" });
        };
        Chain::at(crate::harness::open::delta_chain_path(&self.cfg)).save(&link);
        kind("delta")
    }
}

/// The output a shadow request asks for: none on a delta door, whose server prefills only; one
/// token elsewhere, where 0 means the server's own default.
fn cap(mode: Mode) -> u32 {
    if mode == Mode::Delta { 0 } else { 1 }
}
