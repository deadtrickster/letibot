//! The context wall: compaction, reseat and forking - the ways a long
//! conversation is carried onto a smaller prompt, and the arithmetic that decides
//! when each is needed.
use super::*;

/// The watcher a compaction runs so a stop or `/restart` can abandon its summary promptly.
struct CompactionCancel {
    cancel: letibot_http::Cancel,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The watcher that hands a round's blocked prefill to the operator's stop. See
/// `Harness::watch_the_prefill_for_a_stop`.
pub(crate) struct PrefillStop {
    cancel: letibot_http::Cancel,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Raised when what cancelled the read is the operator's line and not a stop.
    line: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// What the engine's cancel flag held before this round, put back on the way out.
    previous: Option<letibot_http::Cancel>,
}

/// A fork registered in the store but not yet the session's conversation. See
/// `Store::put_fork_unsealed`.
pub(crate) struct UnsealedFork {
    transcript_id: String,
    fingerprint: String,
}

/// What a fork carries verbatim, and why: bundled rather than passed as three arguments, because a tail has
/// contents, it may have started mid-exchange, and it has a reason for being what it is. Splitting them is how
/// one of the three comes to be updated without the others.
pub struct ForkTail<'a> {
    pub items: &'a [TranscriptItem],
    /// Non-zero when the tail could not start at an exchange boundary.
    pub split: Option<TailSplit>,
    /// One of [`letibot_turn::TAIL_BECAUSE`], on the wire as `tail.because`. Empty for a
    /// fork that carries no tail *and* is not a compaction - a re-seat, a re-ingest  -
    /// where a reason would be a claim about a decision nobody made.
    pub because: &'static str,
}

impl ForkTail<'_> {
    /// No tail at all, and no reason. What a re-seat and a re-ingest pass.
    pub const NONE: ForkTail<'static> = ForkTail {
        items: &[],
        split: None,
        because: "",
    };
}

/// What a compaction fork actually did, in numbers rather than the word compacted: the claim is cheap and the
/// evidence is what makes it checkable. `was_tokens` against `base_tokens` is the reduction an operator can see,
/// and `parent_id` with `forked_at` is where the old conversation went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkReport {
    pub transcript_id: String,
    pub parent_id: String,
    /// The session log's seq at the fork.
    pub forked_at: u64,
    /// The old transcript's token count, measured before anything was dropped.
    pub was_tokens: usize,
    /// The new base: the prefix plus the one summary item.
    pub base_tokens: usize,
    /// The summary ran out of room before it finished, carried so the operator is told on the same line that
    /// says compaction worked: it did work, and what it produced is partial, and those are two facts.
    pub truncated: bool,
    /// How many of the newest items were carried verbatim rather than summarised. A remote model's
    /// tail is opencode's clamp; a local model's is a share of its own window (`local_tail_budget`),
    /// which costs no VRAM the window did not already hold - only room between folds.
    pub tail_items: usize,
    /// Items of the newest exchange left out of the verbatim tail, when it could not start at an exchange
    /// boundary: one big file read is larger than the whole budget. Disclosed rather than left to be discovered,
    /// because such a tail opens with an answer to something no longer present.
    pub tail_dropped: Option<usize>,
    /// The tail as the wire carries it: role and text, in order, so a head can draw the recent past instead of
    /// parsing the note's count. Role is `operator` or `agent`, the vocabulary `Speaker` already uses.
    pub tail_turns: Vec<letibot_sessionlog::event::CompactionTurn>,
    /// Why the tail is what it is - [`ForkTail::because`], carried through so the report
    /// can put it on the wire without recomputing a decision that has already been made.
    pub tail_because: String,
    /// The tail as the WIRE describes it, carrying the reason in the shape both readers share: the object the
    /// warning carries, so the sentence a head draws and the row this report becomes cannot disagree.
    /// `None` for a fork that is not a compaction, where a reason would be a claim nobody made.
    pub tail_why: Option<letibot_sessionlog::event::CompactionTail>,
    /// What the fold was judged by before it was declared, and what it had to cut to get there -
    /// `None` for a fork that is not a compaction, and for a base small enough that the question
    /// never came up.
    pub judged: Option<Judged>,
}

/// The base a fold was judged by, in LEDGER tokens: the prefix (system, tools, standing notes), the
/// record the summary turn wrote and the items kept verbatim, against what the next turn needs.
/// The arithmetic the wall itself uses ([`super::fold_leaves_room`]), so a fold is judged by the
/// request it produces and not by what it removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Judged {
    /// prefix + record + the kept items, as the ledger counts them.
    pub base: u64,
    /// `window - headroom`: what the base has to be under.
    pub target: u64,
    /// What the fold cut from its own tail to get there.
    pub cut: Cut,
}

impl Judged {
    /// Whether the base the fold leaves fits the room it leaves it in.
    pub fn fits(&self) -> bool {
        self.base <= self.target
    }
}

/// What a fold cut from its own tail to make the request fit, in LEDGER tokens: the bodies of the
/// largest kept tool results, replaced by one-line stubs the base's own map names, and - as a last
/// resort - the verbatim tail itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cut {
    /// Kept bodies that stand as stubs now.
    pub bodies: usize,
    /// Ledger tokens those stubs freed.
    pub freed: u64,
    /// The verbatim tail was dropped entirely: nothing of the recent past is carried.
    pub tail_dropped: bool,
}

impl Cut {
    /// Nothing was cut: the fold's own plan fitted.
    pub fn nothing(&self) -> bool {
        self.bodies == 0 && !self.tail_dropped
    }
}

/// A fold's verbatim tail as it stands: the items the new base carries after the record, what each
/// costs the request, the plan the fork discloses, and what was cut so far to make them fit. Bundled
/// because the rungs move all four together.
struct KeptTail {
    items: Vec<TranscriptItem>,
    sizes: Vec<u64>,
    plan: TailPlan,
    cut: Cut,
}

/// What a compaction left behind: the fork's numbers and the summary turn's. Two reports because two things
/// happened and both are disclosed, and `cached_tokens` against `reusable` is the measured cache hit the whole
/// cached strategy exists for. The gap between them is the server's, never ours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactReport {
    pub fork: ForkReport,
    pub summary_turn: CompactionOutcome,
    /// Tools the fork's prompt announces that the old one did not: a compaction forks onto the prompt this
    /// daemon seats now, so a conversation started before a tool existed picks it up by compacting, and the
    /// operator is told.
    pub gained: Vec<String>,
    /// Tools the old prompt announced and the new one does not.
    pub lost: Vec<String>,
    /// Did the operator watch the summary being written? The ordinary compaction streams it through the
    /// session's own sink, while the overrun paths summarise a SCRATCH transcript through a `NullSink`, because
    /// forwarding that progress made a head draw the scratch prompt's count as the session's. False means publish.
    pub summary_was_streamed: bool,
    /// What the summary turn cost, when it ran as the progress line: its endings never reach a head,
    /// so the `compacted` row carries the spend for the meter.
    pub summary_cost_micros: Option<u64>,
}

/// What a re-seat did: the fork it made, the summary that carried the conversation
/// across, and - the part the operator asked for - which tools the model can now
/// call that it could not before, and which it has lost.
pub struct ReseatReport {
    pub fork: ForkReport,
    pub summary_turn: CompactionOutcome,
    pub gained: Vec<String>,
    pub lost: Vec<String>,
    /// Tools on both sides whose schema changed: the case that started the stale-prompt notice, and the one
    /// the gained/lost pair is silent about. Named here so the re-seat's report can say the schema the model now
    /// reads is not the one it was using.
    pub grew: Vec<String>,
    /// What changed in each of `grew`, in a phrase - `monitor (new \`github\`)`,
    /// `todo_write (\`todos[].needs[].kind\` gains \`monitor\`)` - so the model is told what to
    /// look for and not only that something moved. See [`schema_change`].
    pub grew_how: Vec<String>,
    /// What the summary turn cost; see [`CompactReport::summary_cost_micros`].
    pub summary_cost_micros: Option<u64>,
    /// How many prompts the operator sent while this carry ran and were put ON TOP of the
    /// conversation it carried, rather than left in the queue lane to open a turn (and a second
    /// prefill) after it. A caller that runs no turn of its own - a `/reseat` - rings for one from
    /// this number: the words are in the transcript and nobody has answered them yet.
    pub riding: usize,
}

/// Each grown tool, named with what changed in it - [`grown_schemas`]'s names, each with
/// [`schema_change`]'s phrase when there is one.
pub(crate) fn grown_with_how(was: &[String], is: &[String]) -> Vec<String> {
    let (old, new) = (tool_schemas(was), tool_schemas(is));
    grown_schemas(was, is)
        .into_iter()
        .map(|name| match (old.get(&name), new.get(&name)) {
            (Some(a), Some(b)) => match schema_change(a, b) {
                Some(how) => format!("{name} ({how})"),
                None => name,
            },
            _ => name,
        })
        .collect()
}

/// What changed between two versions of one tool's schema, in a phrase: new and removed parameters at any
/// depth, values an enum gained or lost, and `wording` when only the text moved. `None` when the two cannot be
/// read. A re-seat says more than `Changed: monitor`.
pub fn schema_change(was: &str, is: &str) -> Option<String> {
    let parse = |s: &str| -> Option<serde_json::Value> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        ["/function/parameters", "/parameters", "/input_schema"]
            .iter()
            .find_map(|p| v.pointer(p).cloned())
    };
    let (a, b) = (parse(was)?, parse(is)?);
    let mut out = Vec::new();
    schema_walk("", &a, &b, &mut out);
    if out.is_empty() {
        out.push("wording".to_string());
    }
    const MOST: usize = 6;
    if out.len() > MOST {
        let more = out.len() - MOST;
        out.truncate(MOST);
        out.push(format!("{more} more"));
    }
    Some(out.join("; "))
}

fn schema_walk(path: &str, a: &serde_json::Value, b: &serde_json::Value, out: &mut Vec<String>) {
    use serde_json::Value;
    let at = |k: &str| {
        if path.is_empty() {
            k.to_string()
        } else {
            format!("{path}.{k}")
        }
    };
    if let (Some(Value::Object(pa)), Some(Value::Object(pb))) =
        (a.get("properties"), b.get("properties"))
    {
        for (k, vb) in pb {
            match pa.get(k) {
                None => out.push(format!("new `{}`", at(k))),
                Some(va) => schema_walk(&at(k), va, vb, out),
            }
        }
        for k in pa.keys().filter(|k| !pb.contains_key(*k)) {
            out.push(format!("no `{}`", at(k)));
        }
    }
    if let (Some(ia), Some(ib)) = (a.get("items"), b.get("items")) {
        schema_walk(&format!("{path}[]"), ia, ib, out);
    }
    // A union of shapes (`anyOf`/`oneOf`): its object variants, compared in order.
    for key in ["anyOf", "oneOf"] {
        if let (Some(Value::Array(va)), Some(Value::Array(vb))) = (a.get(key), b.get(key)) {
            let objects = |v: &Vec<Value>| -> Vec<Value> {
                v.iter()
                    .filter(|x| x.get("properties").is_some())
                    .cloned()
                    .collect()
            };
            for (x, y) in objects(va).iter().zip(objects(vb).iter()) {
                schema_walk(path, x, y, out);
            }
        }
    }
    if let (Some(Value::Array(ea)), Some(Value::Array(eb))) = (a.get("enum"), b.get("enum")) {
        let name = if path.is_empty() { "it" } else { path };
        let word = |v: &Value| {
            v.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string())
        };
        let gained: Vec<String> = eb.iter().filter(|v| !ea.contains(v)).map(word).collect();
        let lost: Vec<String> = ea.iter().filter(|v| !eb.contains(v)).map(word).collect();
        if !gained.is_empty() {
            out.push(format!(
                "`{name}` gains {}",
                gained
                    .iter()
                    .map(|g| format!("`{g}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !lost.is_empty() {
            out.push(format!(
                "`{name}` loses {}",
                lost.iter()
                    .map(|g| format!("`{g}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
}

/// Tools seated on both sides whose schema text differs, sorted - the `grew` half of the
/// stale-prefix comparison, as one function so the notice and the re-seat's report name the
/// same tools.
fn grown_schemas(was: &[String], is: &[String]) -> Vec<String> {
    let (was, is) = (tool_schemas(was), tool_schemas(is));
    is.iter()
        .filter(|(name, schema)| was.get(*name).is_some_and(|old| old != *schema))
        .map(|(name, _)| name.clone())
        .collect()
}

/// The row an automatic reseat leaves: what changed, in the stale card's terms.
pub(crate) fn auto_reseated_line(instructions: bool, notes: bool, r: &ReseatReport) -> String {
    let mut moved: Vec<String> = Vec::new();
    if instructions {
        moved.push("the system instructions changed".into());
    }
    if notes {
        moved.push("the standing notes or skill pins changed".into());
    }
    for (word, names) in [("added", &r.gained), ("gone", &r.lost), ("grew", &r.grew)] {
        if !names.is_empty() {
            moved.push(format!("{word} {}", names.join(", ")));
        }
    }
    if moved.is_empty() {
        moved.push("the prompt changed".into());
    }
    format!(
        "reseated: {}. The conversation was carried across whole.",
        moved.join("; ")
    )
}

/// What the model is told when a reseat lands: one line, and the three things it must not say - no token
/// count, no request to restate the re-seat (a restatement is not work), and no stop asking for `/reseat`,
/// which planted the word it forbade.
pub fn reseated_for_the_model(summarise: bool, r: &ReseatReport) -> String {
    let mut said = String::from("[reseat] Your system prompt and tools were updated");
    if summarise {
        said.push_str("; earlier history is summarised above");
    }
    said.push('.');
    if !r.gained.is_empty() {
        said.push_str(&format!(" New: {}.", r.gained.join(", ")));
    }
    if !r.lost.is_empty() {
        said.push_str(&format!(" Removed: {}.", r.lost.join(", ")));
    }
    if !r.grew.is_empty() {
        let named = if r.grew_how.is_empty() {
            &r.grew
        } else {
            &r.grew_how
        };
        said.push_str(&format!(
            " Changed (read before calling): {}.",
            named.join(", ")
        ));
    }
    said.push_str(" Carry on.");
    said
}

/// What the operator said when a re-seat was held back because the server still held the
/// conversation's prompt warm. Kept by target fingerprint, so it is said once and their answer is
/// not lost between the turn that asked and the turn that acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WarmAnswer {
    /// Asked, and nobody decided — no head, no answer, or words that chose neither option. The
    /// prompt is kept for now (it costs nothing while it is warm) and the question is not asked
    /// again for this target.
    Asked,
    /// The operator's no: keep the prompt this conversation is on. It holds until the prompt moves
    /// again, and the cache going cold does not overturn it.
    Kept,
    /// The operator's yes: re-seat. The next turn does it without putting the question again,
    /// whatever the door says by then.
    Approved,
}

/// The register code for what happened to a held-back re-seat, so a log reader can tell the three
/// endings apart without reading the sentence.
fn warn_code_of(answer: WarmAnswer) -> &'static str {
    match answer {
        WarmAnswer::Kept => "reseat_cache_kept",
        WarmAnswer::Approved => "reseat_cache_approved",
        WarmAnswer::Asked => "reseat_cache_unasked",
    }
}

/// A prompt-cache reading and the door it came from, kept together: a verdict is only actionable
/// with the place it was read at, and the door is what a reader checks a surprising answer against.
struct Probe {
    /// The door, in its own words — a server's address, or a provider API that cannot be asked.
    door: String,
    /// What it said, and which of its replicas said it.
    read: crate::prefix_cache::Reading,
}

impl Probe {
    /// The answer as one clause of a row: the verdict, the replica, the door.
    fn said(&self) -> String {
        format!("{} at {}", self.read.said(), self.door)
    }
}

/// What a base's item is called in a sentence about where the room went: the call and the words it
/// was asked in, the reply's first line, or the row's kind. Clipped, because a name in a warning is
/// an index entry and not the body.
fn kept_label(items: &[TranscriptItem], item: &TranscriptItem) -> String {
    match item {
        TranscriptItem::ToolResult {
            call_id,
            name,
            payload,
            ..
        } => {
            // The call's own arguments are what makes a `bash` result recognisable; a result whose
            // call is not in this base (a fork's row) is named by what it printed.
            let args = items
                .iter()
                .find_map(|i| match i {
                    TranscriptItem::Assistant { tool_calls, .. } => {
                        tool_calls.iter().find(|c| &c.id == call_id)
                    }
                    _ => None,
                })
                .map(|c| c.arguments.as_str());
            let about = match args.and_then(|a| serde_json::from_str::<serde_json::Value>(a).ok()) {
                Some(v) => v
                    .get("command")
                    .or_else(|| v.get("path"))
                    .and_then(|s| s.as_str())
                    .map(str::to_string),
                None => None,
            };
            let what =
                about.unwrap_or_else(|| payload.lines().next().unwrap_or_default().to_string());
            format!("`{name}` {}", clip_line(&what))
        }
        TranscriptItem::Assistant { text, .. } if !text.trim().is_empty() => {
            format!("a reply: {}", clip_line(text))
        }
        TranscriptItem::Assistant { .. } => "a reply with no words".into(),
        TranscriptItem::Reasoning { .. } => "a thinking row".into(),
        TranscriptItem::User { parts, .. } => {
            let text = parts
                .iter()
                .filter_map(|p| match p {
                    letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            format!("a prompt: {}", clip_line(&text))
        }
        TranscriptItem::System { .. } => "the record".into(),
        TranscriptItem::Notice { kind, .. } => format!("a notice ({kind:?})"),
        other => format!("a {}", letibot_tokencore::store::item_kind(other)),
    }
}

/// One line's worth of a text, for a name inside a sentence.
fn clip_line(text: &str) -> String {
    const CLIP: usize = 60;
    let one = text.lines().next().unwrap_or_default().trim();
    match one.char_indices().nth(CLIP) {
        Some((at, _)) => format!("{}…", &one[..at]),
        None => one.to_string(),
    }
}

/// How many of a base's items a warning names. Three is what a sentence can carry and what an
/// operator can act on: a base whose room is in five places is a base with a policy problem.
pub(crate) const WALL_KEPT_NAMED: usize = 3;

impl Harness {
    /// The rows appended since the prompt the last round SENT was measured: the tool results already
    /// in hand, which the round about to run will carry, and which no count has yet judged. Zero
    /// when nothing has measured this transcript (an opening session, or one that just forked), since
    /// then the whole ledger is the prompt and reserving for it twice would fold a conversation that
    /// fits.
    pub(crate) fn pending_since_the_last_round(&self) -> u64 {
        let len = self.sent_len();
        self.wall_anchor
            .as_ref()
            .filter(|a| a.transcript == self.session.transcript_id)
            .map(|a| len.saturating_sub(a.ledger))
            .unwrap_or(0)
    }

    /// The `n` items the session's base carries most of, in the units the window is shown in - the
    /// record and the kept tail, which is everything past the prefix.
    ///
    /// A tool result is named by the call that asked for it and the words it was asked in, because
    /// *a bash result of 14,000 tokens* says nothing a reader can act on. A row whose call is not in
    /// the base (a fork's record) is named by its kind.
    pub(crate) fn biggest_kept(&self, n: usize) -> Vec<crate::wall::Kept> {
        let mut out: Vec<(String, u64)> = Vec::new();
        for (at, item) in self.session.items.iter().enumerate() {
            let Some(tokens) = self.session.ledger.item_tokens(at).map(|t| t.len() as u64) else {
                continue;
            };
            out.push((
                kept_label(&self.session.items, item),
                self.cfg
                    .shown_ledger_tokens(tokens, self.engine.vocab().is_bytes()),
            ));
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.1));
        out.truncate(n);
        out.into_iter()
            .map(|(what, tokens)| crate::wall::Kept { what, tokens })
            .collect()
    }

    /// What the base a fold just opened costs the FIRST request after it: the record and the tail it
    /// carries, which are new bytes behind the system prefix and so cannot come back from the prefix
    /// cache. `ForkReport::base_tokens` is the prefix plus the record and the tail, so the cold part
    /// is what that leaves over the prefix this session speaks under now.
    fn fold_reread_said(&self, fork: &ForkReport) -> String {
        let prefix = self.session.prompt_prefix_len() as u64;
        let cold = (fork.base_tokens as u64).saturating_sub(prefix);
        // The rate is the server's, so the count is divided as the server's: the pair the last round
        // measured turns the ledger's into it. With either missing the count is said alone, in the
        // estimate a byte ledger needs - never its raw bytes under the word token.
        let measured = self.cfg.provider_tokens(cold).zip(self.prefill_rate);
        reread_said(self.fold_shown(cold), measured)
    }

    /// How big this conversation is in the units its wall is in, and the pair every `Config` conversion reads.
    /// Called before every wall decision, since the ledger moves between rounds and a stale pair would convert
    /// those rows by a ratio they have nothing to do with. With nothing measured, it is the estimate.
    pub fn measure_resident(&mut self) -> Resident {
        // What the next request will actually SEND, never the stored ledger's size: a tool
        // result a provider door carries capped is counted capped.
        let len = self.sent_len();
        let sent = self.sent_sizes();
        if self.cfg.ledger_scale.is_none() {
            // A switch cleared the scale (`set_provider`, `set_own_server`): the anchor
            // was a measurement on the model before, and goes with it.
            self.wall_anchor = None;
            // Nothing has measured this ledger, so its bytes are not tokens: a metered session is counted
            // as its provider's last report plus four bytes a token since, while a local session's ledger
            // IS the prompt only on a real vocabulary - a byte ledger is still divided.
            if self.provider.is_none() {
                return Resident {
                    tokens: len / crate::config::ledger_ids_a_token(self.engine.vocab().is_bytes()),
                    measured: None,
                    since: 0,
                };
            }
            let reported = self.reported_now();
            let tokens = crate::config::estimated_before_a_scale(
                reported.as_ref(),
                len,
                self.engine.vocab().is_bytes(),
            );
            let measured = reported
                .as_ref()
                .filter(|_| self.cfg.carried_note().is_none());
            return Resident {
                tokens,
                measured: measured.map(|r| r.tokens),
                since: measured.map_or(0, |r| tokens - r.tokens),
            };
        }
        let Some(anchor) = &self.wall_anchor else {
            return Resident {
                tokens: self
                    .cfg
                    .shown_ledger_tokens(len, self.engine.vocab().is_bytes()),
                measured: None,
                since: 0,
            };
        };
        let (anchor, now) = roll_resident(
            anchor,
            &self.session.transcript_id,
            &self.session.ledger,
            &self.session.items,
            &sent,
            self.session.late_tokens().len() as u64,
            self.provider.is_some(),
            self.echoes_reasoning(),
        );
        self.wall_anchor = Some(anchor);
        if len > 0 && now.tokens > 0 {
            self.cfg.ledger_scale = Some((len, now.tokens));
        }
        now
    }

    /// The prompt's size as the door that last measured it reported it, for a line that only prints
    /// it: a switch's cost and nothing else. `None` when nothing has measured THIS transcript,
    /// which is a session with no round report since it was cut: it has no number, and the ledger is
    /// another unit, so a caller that wants a figure falls back to it knowingly.
    pub(crate) fn measured_prompt(&self) -> Option<u64> {
        self.reported_now().map(|r| r.tokens)
    }

    /// Whether the next request echoes the reasoning it holds - the provider does this for its own reason (a
    /// tool chain without the thought is refused), so it is a fact about the tools, decided in one place and read by
    /// both the request and the count of what that request sends.
    pub(crate) fn echoes_reasoning(&self) -> bool {
        !tool_names(&self.prefix.tools_json).is_empty()
    }

    /// The provider's last report of the conversation this session is on NOW, or nothing. The rule
    /// `roll_resident` applies to its anchor: a fork replaced the base the report counted, so a count
    /// of the old conversation is dropped rather than rolled onto one it never saw.
    fn reported_now(&self) -> Option<ReportedUsage> {
        let reported = self.reported.as_ref()?;
        let len = self.sent_len();
        (reported.transcript == self.session.transcript_id && reported.ledger <= len)
            .then(|| reported.clone())
    }

    /// A ledger count in the units this session's wall is judged in, for a line that only prints it:
    /// [`Harness::measure_resident`]'s number without the roll, which writes state. A metered session
    /// nothing has measured is the estimate, because its ledger bytes are not the provider's tokens.
    pub fn wall_count(&self, ledger: u64) -> u64 {
        if self.provider.is_some() && self.cfg.ledger_scale.is_none() {
            return crate::config::estimated_before_a_scale(
                self.reported_now().as_ref(),
                ledger,
                self.engine.vocab().is_bytes(),
            );
        }
        self.cfg
            .shown_ledger_tokens(ledger, self.engine.vocab().is_bytes())
    }

    /// A fold's ledger count in the units its refusal is worded in: the measured ratio when one
    /// stands, else the four-bytes-a-token estimate on a byte ledger. Never raw ledger bytes.
    fn fold_shown(&self, ledger: u64) -> u64 {
        self.cfg
            .shown_ledger_tokens(ledger, self.engine.vocab().is_bytes())
    }

    /// A door's token count in the fold's ledger units: the measured ledger/provider ratio when one
    /// stands, else the four-bytes-a-token estimate on a byte ledger. A refusal names the door's
    /// tokens while the fold plans in the ledger's, and this is the one conversion between them.
    fn fold_ledger_for_door(&self, door_tokens: u64) -> u64 {
        match self.cfg.scale() {
            Some((ledger, provider)) if ledger > 0 && provider > 0 => {
                ((door_tokens as u128 * ledger as u128) / provider as u128) as u64
            }
            _ => door_tokens.saturating_mul(crate::config::ledger_ids_a_token(
                self.engine.vocab().is_bytes(),
            )),
        }
    }

    /// The shortest record worth writing, in ledger units: [`letibot_turn::MIN_SUMMARY_TOKENS`] are
    /// the model's tokens, and the ledger pays the pair for them - four times as many on a byte
    /// ledger. Judged in the model's tokens alone, a base over the wall read as under it.
    pub(crate) fn shortest_record(&self) -> u64 {
        self.fold_ledger_for_door(letibot_turn::MIN_SUMMARY_TOKENS)
    }

    /// The turn after a re-seat: the model is told it happened and answers. The same seam as
    /// `continue_after_wall` and the nag: a user item in the harness's voice, never readable as the operator's.
    /// A re-seat is a worker command, so it never runs inside a turn, and this is the next boundary.
    pub fn run_after_reseat(&mut self, text: &str) -> Result<Reply, HarnessError> {
        let mut text = text.to_string();
        let riding = self.batch_riding_in();
        if let Some(now) = &riding {
            let batch = now.text();
            if !batch.is_empty() {
                text.push_str("\n\n");
                text.push_str(&batch);
            }
        }
        self.compact_if_at_the_wall();
        self.trail.begin_turn();
        self.trail.say(Speaker::Agent, &text, Some(Instant::now()));
        let mut opened = false;
        let out = self.submit_items_then(
            vec![TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            }],
            |h| {
                opened = true;
                h.the_batch_stored(riding.as_ref());
            },
        );
        self.the_batch_arrived(riding, opened);
        out
    }

    /// The turn after the wall, without a human typing continue. A wall stop ends the turn half-done and the
    /// compaction that follows replaces the transcript, after which nothing ran; so this seam is a user item in
    /// the harness's voice. The tail calls it while there is room and a bound of continuations left.
    pub fn continue_after_wall(&mut self) -> Result<Reply, HarnessError> {
        // No "context wall" sentence: the context check tells the model not to size by it, and the
        // compaction note right above already says what the summary is. Sent only after a real
        // compaction.
        let mut text =
            "Continue from the summary above; don't redo what it records as done.".to_string();
        // A continuation is a turn the model takes anyway, so the held batch rides in.
        let riding = self.batch_riding_in();
        if let Some(now) = &riding {
            let batch = now.text();
            if !batch.is_empty() {
                text.push_str("\n\n");
                text.push_str(&batch);
            }
        }
        self.trail.begin_turn();
        self.trail.say(Speaker::Agent, &text, Some(Instant::now()));
        let mut opened = false;
        let out = self.submit_items_then(
            vec![TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            }],
            |h| {
                opened = true;
                h.the_batch_stored(riding.as_ref());
            },
        );
        self.the_batch_arrived(riding, opened);
        out
    }

    /// The same contract from the side that owns the harness: compact when the next turn would not fit,
    /// announce it in the daemon's own words, and apply the no-progress guard. Returns whether a compaction was
    /// ATTEMPTED, since a wall notice saying so needs it to be a fact.
    pub(crate) fn compact_if_at_the_wall(&mut self) -> bool {
        self.compact_at_the_wall(WallWhy::Tidy)
    }

    /// The other question: a turn was just REFUSED for context length, so is there a way forward? One gate
    /// apart, since this does not read `auto_compact`, which the guard turns off without freeing anything. The
    /// refusal is the evidence, and nothing stands this door down.
    pub(crate) fn compact_because_refused(&mut self) -> bool {
        self.compact_at_the_wall(WallWhy::Refused)
    }

    /// One body, two questions. `should_compact`/`at_the_wall` are the
    /// decision - the arithmetic is NOT copied - and `why` is the only thing the
    /// two doors disagree on.
    fn compact_at_the_wall(&mut self, why: WallWhy) -> bool {
        if self.engine_holds_context() {
            return false;
        }
        // Measured first, so the decision and the line are one count: the roll brings `ledger_scale` to this
        // ledger and the provider-sized count, and `should_compact` on the ledger figure below is then exactly the
        // provider's count against the provider's window.
        let now = self.measure_resident();
        let resident = self.sent_len();
        // The tool results in hand, which the round about to run carries: the one count this door needs
        // and could not derive, since it is a fact about the rounds and not about the ledger.
        let pending = self.pending_since_the_last_round();
        // The one gate the two questions differ by: the pre-emptive door reads `auto_compact` and the threshold,
        // and the refused door reads neither. Which fold, and whether the pre-emptive door stands down, is the wall
        // controller's: one state, changed only by measured counts. The threshold is the ROUND's - a round can
        // add what a turn's sixteenth did not reserve for, and this door has to compact for the round that
        // called it, not for a turn in the abstract.
        let refused = matches!(why, WallWhy::Refused);
        if !refused
            && !self.cfg.pre_emptive_compact_a_round(
                resident,
                self.provider.is_some(),
                self.reported_now().as_ref(),
                self.engine.vocab().is_bytes(),
                pending,
            )
        {
            return false;
        }
        let Some(fold) = self.cfg.wall.fold_for(refused, &self.session.transcript_id) else {
            return false;
        };
        // Shown in the operator's units, decided in the ledger's: the line prints the count the
        // decision was made on, in the window's own units.
        let (w, h) = self.cfg.shown_wall();
        let r = now.tokens;
        let unit = self.token_unit();
        let basis = now.basis();
        // A refusal-answer names what sent it, because the operator watching a
        // session that "compacts automatically" deserves to know why THIS one
        // compacted with the automatic compaction stood down.
        let because = match why {
            WallWhy::Tidy => String::new(),
            WallWhy::Refused => " The turn before this one was refused for length, so this \
                                 compaction is under duress: the refusal is the wall either \
                                 way."
                .into(),
        };
        let pressing = match fold {
            crate::wall::Fold::Ordinary => String::new(),
            f => format!(
                " The last fold was measured still at the wall, so this one is the {} fold.",
                f.name()
            ),
        };
        // And it names the session, for the reason the sibling's line does: the
        // log is one file every daemon appends to, and a child's compaction lines
        // land between its parent's work with nothing to say whose they were.
        eprintln!(
            "  {}: compacting: {r} of {w} {unit} resident{basis}, less than the {h} the \
             next turn needs; {} fold",
            self.cfg.session_id,
            fold.name()
        );
        // An announcement, not a row: the head keeps it as the state behind the progress line,
        // so one compaction draws one durable line, its report. An older head knows no such code
        // and draws the routine row it always drew.
        self.hub.warn(
            "compacting",
            format!(
                "{r} of {w} {unit} resident{basis}, leaving less than the {h} the next \
                 turn needs — compacting now, as one more message so the prefix the \
                 server already holds is reused. This is the wall, not a judgement about \
                 the conversation.{because}{pressing}"
            ),
        );
        let started = Instant::now();
        let sent_before = self.sent_len();
        // The pre-emptive door is the origin of the wait when nothing stamped one earlier: a turn's
        // own stop, a mid-turn fold or a cold wake has already stamped this same wall.
        if !matches!(why, WallWhy::Refused) {
            self.hit_the_wall("pre-turn", 0, r, w, unit.clone());
        }
        let compacted = self.compact_with(fold);
        let ok = compacted.is_ok();
        let stopped = compacted.as_ref().err().map(compaction_failed_because);
        match compacted {
            Ok(report) => self.report_the_fold(report, r, w, h, unit.clone()),
            Err(e) => {
                // Announced and swallowed, as the sibling does: the room check in `submit_as_a_normal_session`
                // decides the turn's fate, so a compaction that did not run leaves no room, and this line is why the
                // operator can see it was tried rather than infer it never was.
                eprintln!("  {}: compaction FAILED: {e}", self.cfg.session_id);
                let detail =
                    if matches!(&e, HarnessError::Turn(letibot_turn::TurnFailure::Cancelled)) {
                        format!(
                            "the automatic compaction was abandoned: {e}. The conversation is as \
                         it was; `/compact` or the next turn runs it again."
                        )
                    } else {
                        format!(
                            "the automatic compaction did not run: {e}. This session is over \
                         its context budget and nothing made room, so the next turn will \
                         hit the context wall. `/compact` retries it."
                        )
                    };
                self.hub.warn("auto_compact_failed", detail);
                // And if this is the first request after a model switch, say how to go back: the compaction runs
                // through this harness and not the turn tail, and it is the door the measured failure took.
                if let Some(said) = self.switch_back_notice(&e) {
                    self.hub.warn("model_switch_refused", said);
                }
            }
        }
        self.meter_compaction(
            if matches!(why, WallWhy::Tidy) {
                "pre-wall"
            } else {
                "refused-door"
            },
            ok,
            started,
            (r, resident, sent_before),
            stopped,
        );
        // It ran. Whether it HELPED is the controller's, in its own words either
        // way; what this answers is the narrower question a caller asks before
        // claiming an attempt was made.
        true
    }

    /// The report a landed fold gets, whoever asked for it: the after-count, the screen's
    /// `compacted` row with its wire, and the log's one line. `r`, `w`, `h` and `unit` are the
    /// counts the door decided on, so screen and log name the pair the fold was planned against.
    ///
    /// Both automatic doors (`compact_at_the_wall`, `Harness::cold_wake_fold`) report here, so
    /// an operator can compare them.
    pub(crate) fn report_the_fold(
        &mut self,
        report: CompactReport,
        r: u64,
        w: u64,
        h: u64,
        unit: String,
    ) {
        // The new base measured in its own right: the fork re-bases the anchor
        // (`roll_resident`), so the wall's next judgement is on that roll and not on the
        // old history's ratio. The screen's sentence carries the after-count.
        self.measure_resident();
        // `Config::scale` and not `ledger_scale`, or a converted count would print beside a unit it
        // had just named as the provider's.
        let scale = self.cfg.scale();
        // An estimate is said as one, with `≈`, until the next round measures it. The report must not print
        // the base's estimate as the measured count it was folded from, and the guard
        // below must not JUDGE that estimate.
        let estimated = self.cfg.wall.awaiting_on(&self.session.transcript_id)
            || self.cfg.carried_note().is_some();
        let scales = crate::sessions::Scales {
            before: scale,
            // The base's own pair when one measured it; else the ratio the whole
            // session is being converted by, which is what `measure_resident` used
            // for the after-count as well.
            after: self.cfg.ledger_scale.or(scale),
            unit: Some(unit),
            estimated,
        };
        let sentence = crate::sessions::compaction_said(&report, scales.clone());
        self.hub.warn_with(
            "compacted",
            sentence.clone(),
            Some(Box::new(crate::sessions::compaction_wire(
                &report,
                "compacted",
                scales,
                r,
                w,
                h,
            ))),
        );
        // Whether it helped is not decided here: a metered base is judged by the first round that measures it, a local one inside `compact_with` where the count is exact.
        // The report is the compaction's one row, so numbers are not repeated and the log stays the operator's account.
        let cut = if report.fork.truncated {
            crate::sessions::SUMMARY_CUT_OFF
        } else {
            ""
        };
        // The log carries the screen's sentence, plus the cut remark only a fold has to say. And the
        // cost, ONCE per fold: what the base it just opened reads again cold, at this session's own
        // measured prefill rate.
        eprintln!(
            "  {}: {}{}",
            self.cfg.session_id,
            compaction_logged(&sentence, cut),
            self.fold_reread_said(&report.fork)
        );
    }

    /// A measured count, into the wall controller: the one place its state changes on a measurement, and the
    /// one place that says so. `count` is in the window's units, either a round's `prompt_tokens` or a local
    /// base's exact size, and the no-progress judgement is made here, not on an estimate.
    pub(crate) fn observe_wall(&mut self, count: u64) {
        let (window, headroom) = self.cfg.shown_wall();
        if window == 0 {
            return;
        }
        let wall = crate::wall::Wall { window, headroom };
        // The ladder's middle rung shrinks a verbatim part: a remote model always has one, and a local
        // model does when its window allows a tail (`local_tail_budget`) - a window too small for one
        // carries the record alone, so there is nothing for that rung to halve.
        let shrinks_a_tail = self.provider.is_some()
            || letibot_turn::tail_budget_with_share(
                self.cfg.planning_window(),
                self.session.prompt_prefix_len() as u64,
                self.cfg.headroom(),
                self.cfg.tail_share_per_mille(),
            )
            .is_some();
        let transcript = self.session.transcript_id.clone();
        let Some(change) = self
            .cfg
            .wall
            .measured(&transcript, count, wall, shrinks_a_tail)
        else {
            return;
        };
        let unit = self.token_unit();
        crate::instruments::wall_change(&self.cfg.session_id, &change, window, &unit);
        use crate::wall::Change;
        let (code, detail) = match change {
            Change::Helped {
                fold,
                before,
                estimate,
                measured,
            } => (
                "auto_compact",
                format!(
                    "measured: the {} fold of {before} left {measured} of {window} {unit} \
                     (estimated ≈ {estimate} before the provider counted it) — room again.",
                    fold.name()
                ),
            ),
            Change::Escalated {
                fold,
                next,
                before,
                estimate,
                measured,
                kept,
            } => {
                // A fold that said it fit and did not is its OWN fault and its own row: the next
                // rung is already chosen, but what the operator needs is that the estimate was
                // wrong and what the base spent the room on. Said once - `measured` moves the state
                // to `Escalating`, and the arm above never fires twice for one fold.
                if estimate + headroom < window {
                    (
                        "compaction_estimate_missed",
                        estimate_missed(fold, estimate, measured, window, headroom, &kept),
                    )
                } else {
                    (
                        "auto_compact",
                        format!(
                            "measured: the {} fold of {before} left {measured} of {window} {unit}, \
                             still within {headroom} of the window — the next compaction is the {} \
                             fold, which keeps less verbatim.",
                            fold.name(),
                            next.name()
                        ),
                    )
                }
            }
            Change::Stuck { before, measured } => {
                self.persist_stuck();
                (
                    "auto_compact_no_progress",
                    format!(
                        "compacted from {before} to {measured} {unit} (MEASURED by the \
                         provider) and that is STILL within {headroom} of the {window} \
                         window after every fold — ordinary, smaller tail, sliced — so \
                         compaction before a turn is off for this session rather than \
                         looping once per turn. A turn the provider refuses is still \
                         folded; a measured count under {} re-arms it, as do `/compact` and \
                         `/auto-compact on`. The summary itself is near the wall: start a \
                         fresh session, or raise --context-window if the server really \
                         has more.",
                        window.saturating_sub(crate::wall::RELEASE_HEADROOMS * headroom)
                    ),
                )
            }
            Change::Released { measured } => {
                self.persist_stuck();
                (
                    "auto_compact",
                    format!(
                        "re-armed: measured {measured} of {window} {unit}, comfortably below \
                         the wall, so compaction before a turn is on again for this session."
                    ),
                )
            }
        };
        eprintln!("  {}: {detail}", self.cfg.session_id);
        self.hub.warn(code, detail);
        self.publish_settings();
    }

    /// The operator's re-arm - `/auto-compact on`. Clears `Stuck` (and whatever the
    /// controller was waiting for), and the operator's own `--no-auto-compact` with it:
    /// the verb says ON. Returns the sentence the verb answers with.
    pub fn rearm_auto_compact(&mut self) -> String {
        let was_off = !self.cfg.auto_compact;
        let was = self.cfg.wall.rearm();
        self.cfg.auto_compact = true;
        if was {
            self.persist_stuck();
        }
        self.publish_settings();
        match (was || was_off, self.cfg.wall.last_measured) {
            (false, _) => "automatic compaction was already on".into(),
            (true, Some(n)) => format!(
                "automatic compaction is on again; the last measured count was {n} {}",
                self.token_unit()
            ),
            (true, None) => "automatic compaction is on again".into(),
        }
    }

    /// Whether the count is the estimate of a metered base no round has measured  -
    /// the one count no wall judgement is made on (`crate::wall`).
    pub fn base_is_unmeasured(&self) -> bool {
        self.provider.is_some() && self.cfg.wall.awaiting_on(&self.session.transcript_id)
    }

    /// The wall controller's state, for a caller that reports it.
    pub fn wall(&self) -> &crate::wall::WallControl {
        &self.cfg.wall
    }

    /// The controller's `Stuck` on the session row, or its absence - the v19 pair is
    /// the durable half, so a restart comes back stuck exactly when the controller was.
    pub(crate) fn persist_stuck(&mut self) {
        let pair = self.cfg.wall.stuck_pair();
        if let Some(store) = &self.store
            && let Err(e) = store.set_auto_compact_stood_down(&self.cfg.session_id, pair)
        {
            // Said, not swallowed: the in-memory state is right for this process; the
            // row is what a restart reads.
            eprintln!(
                "  {}: could not write the wall controller's state to the store: {e}",
                self.cfg.session_id
            );
            self.hub.warn(
                "auto_compact_no_progress",
                format!(
                    "the wall controller's state could not be written down: {e}. It holds \
                     until this daemon stops."
                ),
            );
        }
    }

    pub fn compact(&mut self) -> Result<CompactReport, HarnessError> {
        if self.engine_holds_context() {
            return Err(HarnessError::Setup(
                "this session runs on Claude Code, which keeps and compacts its own context. \
                 letibot's copy is never sent, so there is nothing for letibot to fold."
                    .into(),
            ));
        }
        // Said before the `compacting` line below - a refusal to attempt is not a fold
        // that started.
        if let Some(e) = self.no_window_to_fold_in() {
            return Err(e);
        }
        // The running phase, said before the summary turn starts: a head draws it as the progress
        // line with its clock, and the `compacted` row ends it.
        self.hub
            .warn("compacting", compacting_said(&self.model_name()));
        self.compact_with(crate::wall::Fold::Ordinary)
    }

    /// Why a fold cannot be planned here at all, if it cannot. `fold_budget` is
    /// `u64::MAX` with no planning window, which plans a fold that fits any door - and a METERED
    /// door always has a window, whether the catalogue named it or not: the first ask of the
    /// whole history is more than it can read, and the bill is not where to learn the number.
    /// The daemon's own server keeps the old path: there the server's `n_ctx` refuses with its
    /// own numbers and the re-plan below sizes the next ask by them.
    pub(crate) fn no_window_to_fold_in(&self) -> Option<HarnessError> {
        if self.cfg.provider.is_some() && self.cfg.planning_window().is_none() {
            return Some(HarnessError::Setup(format!(
                "no context window is known for {}, so a fold cannot be planned inside it and \
                 none was attempted: the first ask would be the whole conversation. Give the \
                 model a window - `window = ...` on its door in providers.toml, or \
                 `--context-window` - and ask again.",
                self.model_name()
            )));
        }
        None
    }

    /// A summary that proposed tool calls is not a record, so the turn is refused and what it
    /// appended is taken back: at the wall the conversation is already short, and a retry that
    /// still carried its predecessor would spend the room this one came to find.
    fn refuse_the_summary(&mut self, mark: usize, witness: Option<PrefixWitness>, calls: usize) {
        let spent = self.session.items.len().saturating_sub(mark);
        letibot_turn::undo_refused_summary(&mut self.session, mark, witness);
        self.restate_footprint();
        self.hub.warn(
            "summary_refused",
            format!(
                "the summary turn proposed {calls} tool call(s) instead of a record, so it was \
                 refused and the {spent} row(s) it added were taken back. Nothing was compacted \
                 and the conversation is as it was."
            ),
        );
    }

    /// A compaction with the fold named: `compact` is the ordinary one `/compact` asks for, and the wall
    /// controller names a harder one when a measured count said the last did not make room. Every fold that lands
    /// is reported to the controller HERE, whoever asked, so a `/compact` on a stuck session restarts the ladder.
    pub fn compact_with(&mut self, fold: crate::wall::Fold) -> Result<CompactReport, HarnessError> {
        // The same refusal on the wall controller's door, which never passes `compact`.
        if let Some(e) = self.no_window_to_fold_in() {
            return Err(e);
        }
        let before = self.measure_resident().tokens;
        self.compacting = true;
        // A compaction forks, so the turn that follows begins on a record: the `steer_` input's
        // `after` says so, and a `compact_` layer's `wait` takes it back inside.
        self.folded = true;
        let (watch, previous) = self.watch_compaction_cancel();
        let out = self.compact_inner(fold);
        let _ = self.end_compaction_cancel(watch, previous);
        self.compacting = false;
        if out.is_err() {
            self.folded = false;
            // A fold that did not land evicted nothing: its map would be a list of bodies the
            // conversation still holds, and the next fork would write it under a record as if they
            // were gone.
            self.recall_map.clear();
        }
        if out.is_ok() {
            // The fold the operator waited for has landed, so the pending choice is spent.
            self.clear_reseat_at_compaction();
            // What reached the session while the fold ran, said into the base it landed: a room line,
            // a child's answer or a job's end is the NEWEST thing the conversation has, and the fork
            // has just replaced the conversation it arrived in. Said before the wall is measured, so
            // the count the controller reads is the base as it now stands.
            self.say_what_the_fold_held();
            let base = self.measure_resident();
            let transcript = self.session.transcript_id.clone();
            // What the new base carries most of, in the units the wall is judged in: the answer to
            // *where did the room go* for the warning that says the estimate was wrong.
            let kept = self.biggest_kept(WALL_KEPT_NAMED);
            if self
                .cfg
                .wall
                .folded(fold, &transcript, before, base.tokens, kept)
            {
                // It was stuck; the row says so until it is told otherwise.
                self.persist_stuck();
            }
            if self.provider.is_none() {
                self.observe_wall(base.tokens);
            }
            self.publish_settings();
            // The switch whose moment is a fold stands HERE, and nowhere else: the summary turn above
            // was written on the model the session was on, and the round that goes on this compacted
            // base is the new model's first. A switch waiting for any other moment is untouched.
            self.apply_a_switch_the_fold_brought();
        }
        out
    }

    /// Watch for a stop or `/restart` while a compaction runs, and hand back the flag the engine
    /// and its HTTP reads poll. The returned previous flag is restored when the fold ends.
    fn watch_compaction_cancel(&mut self) -> (CompactionCancel, Option<letibot_http::Cancel>) {
        let cancel = letibot_http::Cancel::new();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = {
            let (cancel, done) = (cancel.clone(), done.clone());
            let (hub, registry) = (self.hub.clone(), self.session_registry.clone());
            std::thread::Builder::new()
                .name("compaction-cancel".into())
                .spawn(move || {
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        if hub.has_queued_interrupt() || hub.is_closed() || registry.is_closing() {
                            cancel.cancel();
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                })
                .ok()
        };
        let previous = self.engine.cancel.replace(cancel.clone());
        (
            CompactionCancel {
                cancel,
                done,
                thread,
            },
            previous,
        )
    }

    /// End the watcher, restore the engine's cancel flag, and consume an interrupt that caused
    /// the cancellation so the next door does not report an idle interrupt after the fold.
    fn end_compaction_cancel(
        &mut self,
        watch: CompactionCancel,
        previous: Option<letibot_http::Cancel>,
    ) -> bool {
        self.engine.cancel = previous;
        watch.done.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = watch.thread {
            let _ = t.join();
        }
        let cancelled = watch.cancel.is_cancelled();
        if cancelled && let Some((_reason, by)) = self.hub.take_queued_interrupt() {
            self.stop_children(crate::stop_cause::into_stop_by(by));
        }
        cancelled
    }

    /// A local round's prefill is a read blocked on a server that has said nothing yet, so the
    /// stream's per-frame escape hatch cannot reach it: until the round speaks, its read carries
    /// the engine's cancel flag, raised when this session's hub holds the operator's stop.
    /// Armed only while nothing has been said - once a delta arrives the frame loop has the door,
    /// and cancelling there would cut the read before a steering message could be taken.
    ///
    /// The operator's line cuts the same read, up to the first delta (`streamed`): a progress
    /// reading sets `spoke` and is not output.
    pub(crate) fn watch_the_prefill_for_a_stop(
        &mut self,
        spoke: std::sync::Arc<std::sync::atomic::AtomicBool>,
        streamed: std::sync::Arc<std::sync::atomic::AtomicBool>,
        lines_cut: bool,
    ) -> PrefillStop {
        let cancel = letibot_http::Cancel::new();
        let line = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = {
            let (cancel, done, line) = (cancel.clone(), done.clone(), line.clone());
            let hub = self.hub.clone();
            std::thread::Builder::new()
                .name("prefill-cancel".into())
                .spawn(move || {
                    while !done.load(std::sync::atomic::Ordering::Relaxed)
                        && !streamed.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        let quiet = !spoke.load(std::sync::atomic::Ordering::Relaxed);
                        if quiet && hub.has_queued_interrupt() {
                            cancel.cancel();
                            break;
                        }
                        if lines_cut
                            && !hub.has_queued_interrupt()
                            && hub.has_queued_operator_line()
                        {
                            line.store(true, std::sync::atomic::Ordering::SeqCst);
                            cancel.cancel();
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                })
                .ok()
        };
        let previous = self.engine.cancel.replace(cancel.clone());
        self.engine.cut_for_a_line = Some(line.clone());
        PrefillStop {
            cancel,
            done,
            thread,
            line,
            previous,
        }
    }

    /// Stop the watcher and put the engine's flag back. A read the stop abandoned IS the answer to
    /// the interrupt, so the interrupt is spent: left queued it would stop the next round as well.
    /// A read the operator's line cut leaves any stop queued: that one is the next poll's to hear.
    pub(crate) fn end_the_prefill_watch(&mut self, watch: PrefillStop) {
        self.engine.cancel = watch.previous;
        self.engine.cut_for_a_line = None;
        watch.done.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = watch.thread {
            let _ = t.join();
        }
        if watch.cancel.is_cancelled()
            && !watch.line.load(std::sync::atomic::Ordering::SeqCst)
            && let Some((_reason, by)) = self.hub.take_queued_interrupt()
        {
            self.stop_children(crate::stop_cause::into_stop_by(by));
        }
    }

    /// What arrived while the fold ran, said as the FIRST row the new base carries: the room's pen
    /// and the watcher's queue hold a delivery for a turn that is running, and a fold is not a turn,
    /// so left there it waits for a wake that may be another fold away. `pub(crate)` so the fold's
    /// own tests can drive the door without a provider.
    pub(crate) fn say_what_the_fold_held(&mut self) {
        let Some(d) = self.deliveries() else {
            return;
        };
        // One take, the door a wake uses: the room's lines and the results in arrival order. The
        // fold that FAILS never reaches this, so it takes nothing and needs no put-back.
        let gatekeepers = &self.gatekeepers;
        let now = d.between_turns_unread(
            |c| gatekeepers.contains(&c.job),
            crate::delivery::Rule::TurnEnd,
        );
        if now.is_empty() {
            return;
        }
        let text = now.text();
        self.trail.say(Speaker::Agent, &text, Some(Instant::now()));
        let mut sink = CapturingSink::new(self.hub.clone());
        let row = TranscriptItem::User {
            // The harness's own voice, the same row a wake writes: this is the session telling
            // itself what reached it, never the words of whoever sent it.
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text { text }],
        };
        match self
            .session
            .append_items(&self.engine, std::slice::from_ref(&row), &mut sink)
        {
            Ok(()) => {
                // With the row, so the door that pairs a row with its announcement judges this one
                // like every other append.
                self.reconcile(&mut sink, std::slice::from_ref(&row));
                if let Err(e) = self.persist() {
                    self.hub.warn(
                        "fork_unstored",
                        format!(
                            "what reached this session during the fold is in the conversation \
                             and not yet in the store ({e}); it is written with the next store \
                             write, and until it is, the delivery is still owed - so a restart \
                             says it again rather than losing it"
                        ),
                    );
                    // The store did not keep the row, so nothing here may say the model has been
                    // told: an owed delivery is what lets a restart say it a second time instead
                    // of losing it. The row lands with the next store write.
                    return;
                }
                // Said, so the same delivery is not owed again: the store's `delivered`, the room's
                // seen mark, and the one line each in the delivery log.
                d.stored(&now);
            }
            Err(e) => {
                // The ledger refused the row, so nothing was said: hand it all back, unacked, and
                // the next door says it in the conversation as it stands.
                d.put_back(now);
                self.hub.warn(
                    "fork_unstored",
                    format!(
                        "what reached this session during the fold could not be added to the \
                         compacted conversation ({e}); it is held again and the next turn says it"
                    ),
                );
            }
        }
    }

    /// The prompt this daemon would seat a NEW conversation with, and the store row for it, or `None` when that
    /// is already the prompt being spoken. `/reseat` and every compaction fork want the same two values, and the
    /// probe render is what makes the row honest. Public so the re-seat half is testable offline.
    pub fn reseat_target(&mut self) -> Result<Option<(StablePrefix, String)>, HarnessError> {
        // Every base rebuild computes its next prefix through here: `/compact`, the wall, `/reseat`,
        // `/reingest`. The late tier is re-read when the fork opens the next base (`fork_onto`),
        // never by a probe: rewriting the first user turn in place re-prefills the history behind it.
        match self.reseat_candidate() {
            None => Ok(None),
            Some(next) => self.seat_target(next).map(Some),
        }
    }

    /// Re-read the notes and seat the late tier in place: no prefix row moves, so no re-prefill.
    /// Run when a fork opens the next base, after the request that made it is out.
    fn refresh_late_from_disk(&mut self) {
        let (late, told) = self.late_with_live_notes();
        self.late_lines = told.lines.clone();
        self.late_told = told;
        if late != self.late_system {
            self.set_late_system(late);
        }
        self.pin_late_tool_notes();
    }

    /// The prompt a fork would land on, decided and NOT yet recorded: the first half of `reseat_target`, for a
    /// caller with a check to make first. `reingest` once refused an over-window carry after the prompt had moved
    /// and a row had been written, so every refused attempt left an orphan. `None` when unchanged or storeless.
    fn reseat_candidate(&mut self) -> Option<StablePrefix> {
        let system = self.system_with_live_notes();
        let next = StablePrefix {
            system,
            tools_json: crate::harness::open::head_tools_json(
                &self.render,
                &self.runtime.registry,
                crate::harness::open::room_shape(&self.cfg),
            ),
        };
        if next == self.prefix {
            self.cfg.system = next.system;
            return None;
        }
        // No store is not a refusal here - a compaction without one refuses later
        // and for its own reason. It is simply nowhere to record a new prefix, so
        // the fork keeps the old one.
        self.store.as_ref()?;
        Some(next)
    }

    /// The prompt a TURN would be sent if it ran now, for the decision `auto_reseat_before_turn`
    /// makes: the composition this build holds (`base_system`, which a `/system` line can move) with
    /// the notes section the session was SEATED with, and the tools seated now. The notes are
    /// deliberately not re-read here - a note written mid-session is a hint on disk, not a rewrite of
    /// message 0, and it is folded in at the next base rebuild's fork. Two
    /// things follow: a note never makes this answer `Some`, and every answer it does give is a change
    /// a tail row could not carry, which is what a re-seat exists for.
    pub(super) fn stale_candidate(&self) -> Option<StablePrefix> {
        let next = StablePrefix {
            system: crate::standing_notes::replace(
                &self.base_system,
                crate::standing_notes::carried(&self.prefix.system),
            ),
            tools_json: crate::harness::open::head_tools_json(
                &self.render,
                &self.runtime.registry,
                crate::harness::open::room_shape(&self.cfg),
            ),
        };
        (next != self.prefix).then_some(next)
    }

    /// A move that changed only the rules TEXT is guidance, and guidance has a cheaper road to a
    /// live conversation than a re-prefill: the tail of the next turn, and the head at the next
    /// fold. Carrying the conversation onto the new bytes prefills all of it again — measured on a
    /// live DeepSeek session 2026-12-30 at 93k tokens and 54 s of prompt eval, to land one reworded
    /// worktree rule — and every session that was alive when the build shipped pays it on its next
    /// turn. The fold rebuilds the prompt anyway, so waiting for it costs nothing extra; an
    /// explicit `/reseat` remains the way to land the words now. Nothing here is a promise written
    /// to the store: `compact_inner` reseats unconditionally, so the fold adopts whatever the build
    /// composes whether or not anyone chose it.
    ///
    /// It is reached only where nothing else has decided the re-ingest is owed anyway: a door that
    /// says the prompt is gone, a hit no restore is proven to land, and an operator's yes all mean
    /// this turn is buying a cold prefill regardless, and there the new bytes ride it for free.
    fn defer_rules_move(&mut self, want: &str, was: &str, now: &str) {
        if self.rules_move.as_ref().is_some_and(|m| m.target == want) {
            return;
        }
        let line = moved_rules_line(was, now);
        self.hub.warn(
            "rules_move_deferred",
            format!(
                "the build's rules changed since this session was seated. The seated bytes stay in \
                 force; the new wording lands at the next fold, or on an explicit /reseat. {line}"
            ),
        );
        self.rules_move = Some(RulesMove {
            target: want.to_string(),
            line,
            told: false,
        });
    }

    /// The tail row for a rules-text move this session was NOT carried onto: what the new rules
    /// say, in the lines that differ. Spent by the turn that says it; a newer target says it again.
    pub(crate) fn rules_move_news(&mut self) -> Option<String> {
        let m = self.rules_move.as_mut()?;
        if m.told {
            return None;
        }
        m.told = true;
        Some(m.line.clone())
    }

    /// The head as this turn would send it, in the four parts a door's template joins.
    fn head_as_sent(&self) -> super::prefix_watch::Sent {
        super::prefix_watch::Sent {
            effort: self.cfg.effort.clone().unwrap_or_default(),
            head: self.prefix.system.clone(),
            tools: self.prefix.tools_json.join("\u{1}"),
            late: self.late_system.clone(),
            resident: self.meter.last_fill().map(|(resident, _)| resident),
        }
    }

    /// The head this turn sends against the head the turn before sent. Where they part, every row
    /// behind the cut re-prefills; this is the one line that says so, once per turn, whatever made
    /// the bytes move — a re-seat that was allowed, a late tier re-read off disk, a `/model` switch
    /// that changed the dialect's rendering. It records and decides nothing: the decision about a
    /// moved prompt is `auto_reseat_before_turn`'s, and the row is `prefix_break`, which the hub
    /// shows and the metrics tap counts.
    pub(crate) fn watch_prompt_prefix(&mut self) {
        let now = self.head_as_sent();
        if self.late_unpinned {
            self.late_unpinned = false;
            self.hub.warn(
                "prefix_break",
                "this conversation has rows and no recorded late tier, so this build's tier is \
                 what it sends now and the rows behind it re-prefill. Nothing on disk says what \
                 the bytes were: the pin was written after this conversation opened."
                    .to_string(),
            );
        }
        if let Some(was) = self.prompt_sent.as_ref() {
            let ids_a_token = crate::config::ledger_ids_a_token(self.engine.vocab().is_bytes());
            if let Some(b) = super::prefix_watch::diff(was, &now, ids_a_token) {
                self.hub.warn("prefix_break", b.line());
            }
        }
        self.prompt_sent = Some(now);
    }

    /// The prompt this daemon would compose now: `base_system` with the standing notes and the skill
    /// pins re-read off disk. The ONE place the section is refreshed, so every base rebuild - the
    /// compaction, `/reseat`, a re-ingest, `/clear`, a prune and a model switch - lands on the same
    /// notes, and a notes change therefore needs no re-seat of its own: it rides whichever rebuild
    /// comes next.
    fn system_with_live_notes(&self) -> String {
        self.system_with_live_notes_measured(self.engine.vocab())
    }

    /// [`Self::system_with_live_notes`] with the counter named, for the one caller whose engine is
    /// not `self.engine` yet: a model switch measures the section with the vocabulary it is moving
    /// TO, which is what every later base rebuild will measure it with.
    pub(super) fn system_with_live_notes_measured(
        &self,
        _vocab: &letibot_tokencore::Vocab,
    ) -> String {
        // The head carries no standing notes and no standing-notes markers on any path;
        // every note is re-read in the late tier by `late_with_live_notes_measured`, so the head
        // this build composes is fixed for the session's whole life.
        self.base_system.clone()
    }

    /// Tier 3 as this build would compose it now, with the notes listing re-read and the same
    /// session facts `compose_for_seat` had, and what it was composed from.
    fn late_with_live_notes_measured(
        &self,
        vocab: &letibot_tokencore::Vocab,
    ) -> (String, late_pin::Told) {
        let declared = crate::standing_notes::preloaded(self.skills.as_ref(), &self.cfg.skills);
        let files = crate::standing_notes::Reader::new(&*self.runtime.backend, &self.cfg.workspace)
            .with_notes(self.cfg.project_notes())
            .with_guidance(open::role_guidance(&self.cfg));
        let notes = crate::standing_notes::section_tiers(
            &files,
            &self.cfg.global_notes(),
            &self.cfg.box_dirs,
            vocab,
            Some(self.skills.as_ref()),
            declared.as_deref(),
        );
        // A session with no seat overlay seats the same late tier `open` did - its seat's
        // own working rules, the standing instruction index and the notes listing.
        let seat = self.cfg.seat_facts.clone().unwrap_or_default();
        let compose = |shared: Option<&str>, late: Option<&str>| match &self.cfg.seat_overlay {
            None => self.cfg.late_for_no_overlay(&seat, shared, late),
            Some(overlay) => self.cfg.late_system_for(&seat, overlay, shared, late),
        };
        let text = compose(notes.shared.as_deref(), notes.late.as_deref());
        let lines = late_pin::lines_of(&compose(notes.skills.as_deref(), None));
        let files = notes.files;
        (text, late_pin::Told { files, lines })
    }

    fn late_with_live_notes(&self) -> (String, late_pin::Told) {
        self.late_with_live_notes_measured(self.engine.vocab())
    }

    /// Record the prompt [`Self::reseat_candidate`] decided: its `stable_prefix` row, and
    /// `cfg.system` moved to it - the second half of [`Self::reseat_target`].
    fn seat_target(&mut self, next: StablePrefix) -> Result<(StablePrefix, String), HarnessError> {
        let measured = self
            .engine
            .open(&format!("{}#reseat-probe", self.cfg.session_id), &next)
            .map_err(|e| HarnessError::Setup(format!("rendering the new prompt: {e}")))?;
        let rec = StablePrefixRecord {
            dialect_sha: hex32(&self.render.spec().template_sha),
            system: next.system.clone(),
            tools_json: next.tools_json.clone(),
            tokens: measured.ledger.prefix_tokens().to_vec(),
            h_init: measured.ledger.h_init(),
            vocab_source: self.engine.vocab().source().to_string(),
            effort: self.cfg.effort.clone(),
        };
        drop(measured);
        let id = self
            .store
            .as_ref()
            .ok_or_else(|| HarnessError::Setup("no store to record the new prompt in".into()))?
            .put_stable_prefix(&rec)
            .map_err(|e| HarnessError::Store(e.to_string()))?;
        self.cfg.system = next.system.clone();
        Ok((next, id))
    }

    /// Re-seat without summarising: carry the whole conversation across through `fork_to_summary`, since a
    /// tool's schema lives in the stable prefix and a schema change needs a fork. It costs a cold prefill of the
    /// whole history, the trade against a summary, and refuses where the carry could not be prefilled.
    pub fn reingest(&mut self) -> Result<ReseatReport, HarnessError> {
        self.reingest_riding(true)
    }

    /// `reingest`, with the choice about the operator's prompts made explicit: `ride` puts what they
    /// sent while this ran on top of the conversation being carried (see [`Harness::ride_the_carry`]).
    /// A turn that is opening carries with `false`, because it has rows of its own to put FIRST and
    /// takes the lane itself, after them.
    pub(crate) fn reingest_riding(&mut self, ride: bool) -> Result<ReseatReport, HarnessError> {
        if self.store.is_none() {
            return Err(HarnessError::Setup(
                "re-seating forks the conversation onto a new prompt, and a fork needs a \
                 store to write it to; this session has none."
                    .into(),
            ));
        }
        // Decided, not yet recorded: the row and `cfg.system` wait for the fit check below, so a
        // refusal changes nothing.
        let Some(next) = self.reseat_candidate() else {
            return Err(HarnessError::Setup(
                "this conversation's prompt already carries exactly the tools that are \
                 seated, so there is nothing to re-seat."
                    .into(),
            ));
        };
        // The carry has to fit, and fit has to be measured in ONE unit: the ledger over-counts against a
        // provider, since it holds the reasoning rows the provider drops. Convert to the PROVIDER's units and compare
        // there, and when nobody has measured the ratio, do NOT refuse, because the error is all one way.
        let per_item: Vec<u64> = (0..self.session.items.len())
            .map(|i| {
                self.session
                    .ledger
                    .item_tokens(i)
                    .map(|t| t.len() as u64)
                    .unwrap_or(0)
            })
            .collect();
        let resident: u64 = per_item.iter().sum();
        // In the provider's units where they differ, and the ledger's where they
        // do not - a local endpoint counts with the vocabulary the ledger uses, so
        // `provider_tokens` is `None` there and the ledger figure IS the figure.
        let carried = match self.provider.is_some() {
            true => self.cfg.provider_tokens(resident),
            false => Some(resident),
        };
        let fit = match (self.cfg.context_window, carried) {
            (Some(window), Some(carried)) => verbatim_fit(carried, window, self.cfg.headroom()),
            _ => VerbatimFit::Fits,
        };
        // Taken HERE - once a carry is really going to happen, and before the prompt is recorded -
        // so that every failure below hands them back. A re-ingest that refused has re-seated nothing, and
        // a prompt folded into a carry that did not land would be in no transcript at all: the operator's
        // words would be gone with the failure. The fit is measured against the conversation as it stands,
        // without them: one prompt more or less does not decide whether a conversation fits, and the turn
        // that carries it checks its own wall with it in the ledger.
        let riding = if ride {
            self.ride_the_carry()
        } else {
            Vec::new()
        };
        let rode = riding.len();
        if let Some(window) = self.cfg.context_window
            && let Some(carried) = carried
            && fit == VerbatimFit::Over
        {
            let note = if carried == resident {
                String::new()
            } else {
                format!(
                    " (that is {resident} token(s) in this box's own ledger; the provider \
                     counts the same conversation as {carried}, and its number is the one \
                     that decides)"
                )
            };
            self.give_the_carry_back(riding);
            return Err(HarnessError::Setup(format!(
                "carrying this conversation verbatim would put {carried} token(s) in front \
                 of a {window}-token window{note}, which is more than the window holds. \
                 Re-seating without summarising only works while the conversation still \
                 fits; `/reseat summarise` summarises and fits, and `/compact` does the \
                 same without changing the prompt. Nothing was changed."
            )));
        }
        // The fit is checked: now the prompt is recorded.
        let (next, next_id) = match self.seat_target(next) {
            Ok(v) => v,
            Err(e) => {
                self.give_the_carry_back(riding);
                return Err(e);
            }
        };
        // Unmeasured ratio: carry it, and say that the fit was not checked rather
        // than pretend either way. The first metered turn measures the scale, so
        // this is a window of one turn per daemon and not a standing hole.
        if carried.is_none() {
            self.hub.warn(
                "reseat_unchecked",
                format!(
                    "this session has not taken a metered turn yet, so how the provider \
                     counts it is unmeasured and the carry could not be checked against \
                     the window. Going ahead: {resident} token(s) by this box's ledger, \
                     which over-counts what a provider is sent. If the next turn does not \
                     fit, `/compact` is the way back."
                ),
            );
        }

        let before = tool_names(&self.prefix.tools_json);
        let after = tool_names(&next.tools_json);
        let grew = grown_schemas(&self.prefix.tools_json, &next.tools_json);
        let grew_how = grown_with_how(&self.prefix.tools_json, &next.tools_json);
        let mut items: Vec<TranscriptItem> = self.session.items.clone();
        // Whatever rode goes LAST - after all of the history the carry moves - so it is the next
        // thing the model reads, which is what putting it on top means.
        items.extend(riding.iter().map(|(_, item)| item.clone()));

        // No summary turn at all - that is the whole point - so the outcome is
        // the empty one, and `fork_to_summary` reads an empty summary as "this
        // was not a compaction" and writes the note that says so.
        let outcome = CompactionOutcome {
            turn_id: format!("{}#reingest", self.transcript_id),
            summary: String::new(),
            tool_calls: 0,
            truncated: false,
            cached_tokens: 0,
            reusable: 0,
            generated_tokens: 0,
            budget: None,
            fidelity: None,
        };
        self.compacting = true;
        let out = (|| -> Result<ReseatReport, HarnessError> {
            // The whole conversation, carried as it is, which is what a re-ingest is: an empty `because` says no
            // decision about a tail was taken. It goes through `ForkTail` so the fork has one shape for both callers.
            let fork = self.fork_to_summary(
                &outcome,
                Some(&next),
                Some(&next_id),
                ForkTail {
                    items: &items,
                    split: None,
                    because: "",
                },
            )?;
            Ok(ReseatReport {
                fork,
                summary_turn: outcome,
                gained: after.difference(&before).cloned().collect(),
                lost: before.difference(&after).cloned().collect(),
                grew: grew.clone(),
                grew_how: grew_how.clone(),
                summary_cost_micros: None,
                riding: rode,
            })
        })();
        self.compacting = false;
        if out.is_err() {
            self.give_the_carry_back(riding);
        }
        let mut out = out?;
        // And the harness now SPEAKS the prompt the fork landed on, as `reseat` does at the same point. Without
        // this a metered turn was still sent the OLD tool schemas after a `/reseat` that reported them rebuilt, and
        // `reseat_target` then re-forked a session already on the seated prompt.
        self.speak(next, next_id);
        out.gained.sort();
        out.lost.sort();
        self.publish_settings();
        // Under the window but short of a turn's room: the conversation was already this size on the old prompt,
        // and the room a turn needs is the next compaction's to make. So this goes ahead and says so, and it is
        // said once the fork has landed, since a fork that failed re-seated nothing.
        if fit == VerbatimFit::Tight
            && let (Some(window), Some(carried)) = (self.cfg.context_window, carried)
        {
            self.hub.warn(
                "reseat_tight",
                format!(
                    "re-seated verbatim at {carried} of a {window}-token window, less than the \
                     {} a turn needs to the side — as it was before the reseat. That room is \
                     made by compaction, as it would have been without the reseat; \
                     `/compact` makes it now.",
                    self.cfg.headroom()
                ),
            );
        }
        Ok(out)
    }

    /// A carry that did not land has none of these rows in any transcript, so the prompts go
    /// back on the lane they came from, in the order they were typed, and the bell rings so the
    /// session speaks them as soon as it is free - which is what "still pending" has to mean.
    ///
    /// Said once, here, and by one code: a prompt that was never swallowed is not news twice, and an
    /// operator who sent a message during a re-seat that failed needs one sentence saying it is still
    /// coming, not a silence and not two.
    fn give_the_carry_back(
        &self,
        riding: Vec<(letibot_sessionlog::hub::QueuedCommand, TranscriptItem)>,
    ) {
        if riding.is_empty() {
            return;
        }
        let n = riding.len();
        let commands: Vec<_> = riding.into_iter().map(|(cmd, _)| cmd).collect();
        if self.hub.adopt_prompts(commands) {
            self.hub.warn(
                "reseat_prompts_kept",
                format!(
                    "the re-seat did not land, so the {n} prompt(s) sent while it carried are \
                     still queued and run as soon as this session is free. Nothing of them was \
                     written, so nothing is said twice."
                ),
            );
            return;
        }
        // Nowhere to put them back: this session's log is closed. Said plainly, because the words
        // are lost and a warning that implied they were kept would be a lie about the one thing the
        // operator cannot check for themselves.
        self.hub.warn(
            "reseat_prompts_nowhere",
            format!(
                "the re-seat did not land and this session's log is closed, so the {n} prompt(s) \
                 sent while it carried have nowhere to go back to. They were not written to any \
                 transcript."
            ),
        );
    }

    /// Before a turn of a session no person answers: when the TOOLS seated now are not the ones
    /// message 0 announces, carry the conversation onto the prompt a base rebuild composes. Returns
    /// the sentence the turn opens with, or `None`. A refusal is said once per target.
    ///
    /// Notes and skill pins are re-read only at a base rebuild ([`Self::reseat_candidate`]): a
    /// note written mid-session is not worth re-prefilling the whole conversation.
    ///
    /// `over_restart` says this turn opens with the daemon's restart sentence; then a prompt the
    /// server still holds is not re-ingested on the daemon's say-so - the operator is asked.
    pub(crate) fn auto_reseat_before_turn(&mut self, over_restart: bool) -> Option<String> {
        // The reading the daemon took when it announced this restart, for the turn that notice
        // opens — and for no other. Taken before any early return, so a turn that never reaches the
        // question does not leave a stale reading for the next one.
        let announced = self.restart_read.take();
        // A pending choice waits for the fold, which rebuilds the prompt anyway.
        if self.reseat_at_compaction {
            return None;
        }
        // A session that asks re-seats by itself only onto a cold cache of a server we run: the
        // turn prefills the whole conversation anyway, and keeping the old prompt saves nothing.
        let ask = self.cfg.on_stale() == crate::config::OnStale::Ask && self.cfg.own_server();
        if (self.cfg.on_stale() != crate::config::OnStale::Reseat && !ask)
            || self.compacting
            || self.prompt_in_flight.load(Ordering::SeqCst)
            || self.store.is_none()
        {
            return None;
        }
        let next = self.stale_candidate()?;
        // Two fingerprints, because a skill pin or a note is frozen in message 0 too and the
        // card's own one strips them.
        let want = format!(
            "{}:{}",
            prefix_fingerprint(self.cfg.seat, &next),
            notes_fingerprint(&next)
        );
        let have = format!(
            "{}:{}",
            prefix_fingerprint(self.cfg.seat, &self.prefix),
            notes_fingerprint(&self.prefix)
        );
        if want == have || self.auto_reseat_refused.as_deref() == Some(want.as_str()) {
            return None;
        }
        // The operator's own answer about THIS target outranks the door: a yes means this turn
        // re-seats whatever the cache says now, and a no — or a question nobody could be asked —
        // means the warm prompt is kept and the question is not asked twice.
        //
        // The door is asked BEFORE anything is decided, and the reading is kept, because the row
        // that says what happened has to carry the same answer the decision used — including on the
        // path where the answer was "nothing holds it" and the re-seat went ahead anyway.
        let mut probe: Option<Probe> = None;
        if ask {
            // Once per target: the question is about one moved prompt, not one per turn. A hit a
            // door cannot say a restore would land on is nothing held, so the re-seat is folded in
            // rather than left to the card.
            if self.cold_probed.as_deref() == Some(want.as_str()) {
                return None;
            }
            self.cold_probed = Some(want.clone());
            let read = match announced {
                Some(read) => Probe {
                    door: self.prefix_door().describe(),
                    read,
                },
                None => self.probe_prefix_cache(),
            };
            // the rule: at a restart the turn is the prefill itself, so a door that cannot be
            // asked counts as gone; onto a prompt that moved mid-life the card is the person's
            // answer unless the door says the cache holds nothing. A hit that has to be restored
            // is nothing held, unless the server says the restore would work.
            let cold = match over_restart {
                true => !read.read.held_resident(),
                false => read.read.is_cold(),
            };
            if !cold {
                return None;
            }
            probe = Some(read);
        } else {
            match self
                .prefix_warm_answer
                .as_ref()
                .filter(|(target, _)| *target == want)
                .map(|(_, answer)| *answer)
            {
                Some(WarmAnswer::Approved) => {
                    // Spent here: it is an answer about this target, and a prompt that moves again
                    // after this is a new question.
                    self.prefix_warm_answer = None;
                }
                Some(WarmAnswer::Kept) | Some(WarmAnswer::Asked) => return None,
                None if over_restart => {
                    let read = match announced {
                        Some(read) => Probe {
                            door: self.prefix_door().describe(),
                            read,
                        },
                        None => self.probe_prefix_cache(),
                    };
                    let held = self.held_warm_prompt(&want, &read);
                    probe = Some(read);
                    if held {
                        return None;
                    }
                }
                None => {
                    // Mid-life, with no answer from the operator and no restart reading: the only
                    // thing a re-seat would buy here is the new guidance, and guidance alone does
                    // not carry a live conversation onto new bytes. Every other arm has already
                    // decided the re-ingest is owed anyway — the door said nothing holds the
                    // prompt, a hit cannot be proven restorable, or the operator said yes — and
                    // there the new bytes ride a prefill this turn was paying regardless.
                    if rules_only_move(&self.prefix, &next) {
                        self.defer_rules_move(
                            &want,
                            &instructions_of(&self.prefix.system),
                            &instructions_of(&next.system),
                        );
                        return None;
                    }
                }
            }
        }
        let was = self.prefix.clone();
        // Not the riding carry. This turn has rows of its own to put before whatever is in the
        // lane, and `submit_items_then` takes the lane itself, after them, so the order the operator
        // typed two prompts in holds.
        match self.reingest_riding(false) {
            Ok(r) => {
                // The fork lands on the prompt a base rebuild composes, so `self.prefix` is that
                // prompt by the time this returns: the notes it re-read are named here, and the
                // section the model was reading is the one before the fork.
                let instructions =
                    instructions_of(&was.system) != instructions_of(&self.prefix.system);
                let notes = notes_fingerprint(&was) != notes_fingerprint(&self.prefix);
                let mut line = auto_reseated_line(instructions, notes, &r);
                // The verdict this re-seat was made on, and the replica that gave it. Without it a
                // `Gone` that was wrong leaves no trace: the row says the prompt moved and nothing
                // that a cache was asked about it, or where the answer came from.
                if let Some(read) = &probe {
                    line.push_str(&format!(" Prompt cache: {}.", read.said()));
                    // Only a door that says nothing about a restore reads here: its disk or peer
                    // hit has to be moved again, and it does not say what the restore would keep.
                    if read.read.is_warm() && !read.read.held_resident() {
                        line.push_str(
                            " Only a hit in the server's own vram or ram holds a re-seat back: this \
                             one has to be restored, and a restore can miss, so the re-seat is folded \
                             into this turn.",
                        );
                    }
                }
                self.hub.warn("reseated", line);
                let text = reseated_for_the_model(false, &r);
                self.trail.say(Speaker::Agent, &text, Some(Instant::now()));
                Some(text)
            }
            Err(e) => {
                self.auto_reseat_refused = Some(want);
                self.hub.warn(
                    "auto_reseat_failed",
                    format!(
                        "this session's prompt is stale and moving it to the current one \
                         failed, so it runs on the old prompt: {e}"
                    ),
                );
                None
            }
        }
    }

    /// A session that asks, on a server we run that holds nothing of its prompt (or holds it only
    /// where it must be restored and cannot vouch for that): its next turn re-seats by itself, so
    /// there is no card. An unreadable answer keeps the card, and a restart turn withdraws it
    /// ([`Harness::read_the_cache_for_the_restart`]).
    pub(crate) fn cold_cache_reseats(&self) -> bool {
        if self.cfg.on_stale() != crate::config::OnStale::Ask || !self.cfg.own_server() {
            return false;
        }
        self.probe_prefix_cache().read.is_cold()
    }

    /// A restart asks the door once, and the answer does two things that must not disagree: the
    /// turn re-seats unless the prompt is where the next request reads it (the tier test, or
    /// `would_restore` when the door says), and the card the open raised is withdrawn, since
    /// re-seating a current prompt is waste.
    pub(crate) fn read_the_cache_for_the_restart(&mut self) {
        if matches!(self.cfg.on_stale(), crate::config::OnStale::Exempt) {
            // The shadow's prompt is its job's, and no turn of its own moves it.
            return;
        }
        let read = self.probe_prefix_cache();
        // The turn will keep the prompt only for a hit the next request reads where it is — or that
        // the door says a restore would land — so that, not "is it warm somewhere", is what decides
        // whether the card stays.
        let held = read.read.held_resident();
        self.restart_read = Some(read.read);
        if !held {
            self.session_registry
                .set_stale_prefix(&self.cfg.session_id, None, None);
        }
    }

    /// The door this session's turns go through, which is the one the warmth question is put to.
    /// Read now rather than remembered from the open: `/models` moves a conversation between the
    /// daemon's own server, a self-hosted door and a metered API, and a cache question asked of
    /// the wrong door is a wrong answer. `prefix_cache` overrides it — the seam a test sets, or a
    /// caller with a probe of its own wires in.
    fn prefix_door(&self) -> Arc<dyn crate::prefix_cache::PrefixCache> {
        match &self.prefix_cache {
            Some(door) => Arc::clone(door),
            None => crate::prefix_cache::for_session(&self.cfg, self.provider.as_deref()),
        }
    }

    /// The body this session's next round would post, from the backend that would post it: the SAME
    /// builder the real round calls, with the arguments a round called from here would carry. It is
    /// deliberately not assembled here — a probe asked with a body this file shaped would report the
    /// cache of a prompt nobody sends, and the router's answer is about the bytes it is given.
    /// `None` is a session whose next round is not a request we shape: no provider at all (the
    /// daemon's own byte-token `/completion` server), or a door with no probe builder.
    fn next_probe_body(&self) -> Option<String> {
        let provider = self.provider.as_deref()?;
        let system = self.provider_system();
        let items = letibot_transcript::blob::hydrated(&self.session.items);
        let req = letibot_backend::TurnRequest {
            system: &system,
            tools_json: &self.prefix.tools_json,
            items: &items,
            // The rows THIS turn opens with are not in it: the decision is made before they land.
            // They ride at the end, so the prefix the router hashes and the cache holds is the one
            // this body carries, and what they add is cold whichever way the decision goes.
            tail: &[],
            // A round from here is not a cheap wake, and the thinking flag is the engine's own: the
            // two values `run_rounds` would pass at this moment, so the body is the next one's.
            max_output_tokens: None,
            thinking: self.engine.thinking,
            json: false,
        };
        provider.probe_body(&req)
    }

    /// The reading this turn's decision is made on. The body is built only if the door can use
    /// one — a door we do not run says `Gone` without being handed the conversation, and serialising
    /// a whole transcript to post it nowhere is a cost and not a free try.
    fn probe_prefix_cache(&self) -> Probe {
        let door = self.prefix_door();
        Probe {
            door: door.describe(),
            read: door.probe(&mut || self.next_probe_body()),
        }
    }

    /// The prompt moved and this turn opens with the daemon's restart sentence, so a re-seat
    /// would spend a cold prefill on top of the restart's own. The door has been asked; this is
    /// what its answer does.
    ///
    /// `true`: do not re-seat now. The restart sentence goes out alone on the held prompt and the
    /// operator decides between a stale prompt and the box's time. Kept by target, so asked once.
    fn held_warm_prompt(&mut self, want: &str, probe: &Probe) -> bool {
        use crate::prefix_cache::Warmth;
        use letibot_tools::builtins::intent::Question;
        const RESEAT: &str =
            "re-seat onto the current prompt (a cold prefill of the whole conversation)";
        const KEEP: &str = "keep the prompt it is on (the cache stays warm)";
        let Warmth::Warm { .. } = probe.read.warmth else {
            // Gone, or a door that cannot be asked: the re-seat goes ahead, which is what this
            // session did before the seam existed, and the one case that is not worth a question.
            return false;
        };
        if !probe.read.held_resident() {
            // A door that says nothing about a restore leaves a prompt held only on disk or on a
            // peer where it was: it must be moved again, and a restore can miss. That is not the
            // cheap path this question is about, so it is not asked.
            return false;
        }
        // The reading as the row says it: the counts, the tier, the replica that answered and the
        // door it answered from. A warm reading with no replica names the door alone.
        let reading = probe.said();
        let keep = |h: &mut Self, answer, detail: String| {
            h.hub.warn(warn_code_of(answer), detail);
            h.prefix_warm_answer = Some((want.to_string(), answer));
            true
        };
        let asker = self
            .question_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(asker) = asker else {
            return keep(
                self,
                WarmAnswer::Asked,
                format!(
                    "the prompt moved while the daemon was down and the re-seat was held back \
                     because {reading}, but this session has no head to ask: it keeps the prompt \
                     it is on, and re-seats on its own once the cache is gone. `/reseat` now."
                ),
            );
        };
        let q = Question {
            text: format!(
                "The daemon restarted and this session's prompt is stale: this build would seat a \
                 different one. {reading}, so re-seating now costs a cold prefill of the whole \
                 conversation. Re-seat anyway?"
            ),
            options: vec![RESEAT.into(), KEEP.into()],
            verbs: Vec::new(),
            because: "the prompt moved while the daemon was down; the re-seat is otherwise \
                      automatic, and this one is a spend of the box's time rather than a \
                      correction"
                .into(),
            default: None,
            timeout: None,
        };
        match asker.ask(&q) {
            Ok((a, by)) => match a.option {
                Some(0) => keep(
                    self,
                    WarmAnswer::Approved,
                    format!(
                        "{by} chose to re-seat even though {reading}; the next turn moves the \
                         conversation onto the current prompt"
                    ),
                ),
                Some(1) => keep(
                    self,
                    WarmAnswer::Kept,
                    format!(
                        "{by} chose to keep the prompt this conversation is on: {reading}, so it \
                         stays there until the prompt moves again. `/reseat` to move it now."
                    ),
                ),
                // Words instead of a choice, or a deliberate no-answer: neither is the yes a cold
                // prefill needs, and reading them as one would be deciding for the person.
                _ => keep(
                    self,
                    WarmAnswer::Asked,
                    format!(
                        "the re-seat was held back because {reading}; the question was answered \
                         without choosing ({}) so nothing was decided and the prompt is kept. \
                         `/reseat` to move it.",
                        a.free.as_deref().unwrap_or("abstained")
                    ),
                ),
            },
            Err(e) => keep(
                self,
                WarmAnswer::Asked,
                format!(
                    "the re-seat was held back because {reading}, and the question about it was \
                     not answered ({e:?}), so the prompt is kept and the re-seat is not retried. \
                     `/reseat` to move it."
                ),
            ),
        }
    }

    /// Re-seat and summarise, replacing the conversation with the summary. This is `/reseat summarise`: the lossy
    /// kind, asked for by name, while a bare `/reseat` runs `reingest`. Reach for it when the point is to shrink as
    /// well as to change message zero.
    pub fn reseat(&mut self) -> Result<ReseatReport, HarnessError> {
        // The summary a re-seat may ask for is a call nobody is waiting on, whoever is watching.
        let _side = self.a_side_call();
        if self.store.is_none() {
            return Err(HarnessError::Setup(
                "re-seating forks the conversation onto a new prompt, and a fork needs a \
                 store to write it to; this session has none."
                    .into(),
            ));
        }
        // The same two values a compaction computes, computed the same way. A
        // `None` here is the conversation already speaking the seated prompt.
        let Some((next, next_id)) = self.reseat_target()? else {
            return Err(HarnessError::Setup(
                "this conversation's prompt already carries exactly the tools that are \
                 seated, so there is nothing to re-seat. Nothing was changed, and nothing \
                 needed to be: every compaction now forks onto the seated prompt, so a \
                 conversation that has compacted since the daemon started is already on it."
                    .into(),
            ));
        };

        let before = tool_names(&self.prefix.tools_json);
        let after = tool_names(&next.tools_json);
        let grew = grown_schemas(&self.prefix.tools_json, &next.tools_json);
        let grew_how = grown_with_how(&self.prefix.tools_json, &next.tools_json);

        self.compacting = true;
        let (watch, previous) = self.watch_compaction_cancel();
        let out = (|| -> Result<ReseatReport, HarnessError> {
            let mut sink = CapturingSink::new(self.hub.clone());
            let system = self.provider_system();
            let answerer = Self::answerer(
                &self.provider,
                &self.prefix,
                &system,
                self.session.late_items(),
            );
            let mut ladder = letibot_http::retry::Ladder::new(letibot_http::retry::Policy::new(
                self.cfg.http_retries,
            ));
            // The same ask a compaction gets, because this is the same loss: `/reseat summarise`
            // replaces the conversation with a record, and a record sized by the model's guess is the
            // failure at hand. No tail is carried, so nothing is measured as already carried.
            let ask = self
                .cfg
                .planning_window()
                .map(|window| letibot_turn::SummaryAsk {
                    budget: letibot_turn::summary_budget(
                        window,
                        self.session.prompt_prefix_len() as u64,
                        self.cfg.headroom(),
                        self.sent_len(),
                    ),
                    carried: "",
                    // A re-seat that summarises is not a compaction: the `compact_` hook is not asked, so
                    // the record is written on the harness's own template.
                    template: None,
                });
            let mark = self.session.items.len();
            let witness = self.session.witness().cloned();
            let ran = Self::run_summary_turn(
                &mut self.engine,
                &mut self.session,
                &mut sink,
                &mut ladder,
                &super::comeback::SummaryDoor::new(
                    &answerer,
                    &self.hub,
                    self.provider.as_deref(),
                    &self.cfg,
                ),
                ask.as_ref(),
                self.cfg.scale(),
            );
            // The summary turn appends through the engine, not through `reconcile`, so nothing
            // walked the rows it left: the census is restated here, and again by a refusal, which
            // takes those rows back.
            self.restate_footprint();
            let (outcome, summary_cost_micros) = ran?;
            if outcome.tool_calls > 0 {
                self.refuse_the_summary(mark, witness, outcome.tool_calls);
                return Err(HarnessError::Setup(format!(
                    "the summary turn proposed {} tool call(s); a summary is a record, not an action, so nothing was re-seated. The conversation is as it was; try again.",
                    outcome.tool_calls
                )));
            }
            if self.engine.cancel_requested() {
                letibot_turn::undo_refused_summary(&mut self.session, mark, witness.clone());
                self.restate_footprint();
                return Err(HarnessError::Turn(letibot_turn::TurnFailure::Cancelled));
            }
            let fork =
                self.fork_to_summary(&outcome, Some(&next), Some(&next_id), ForkTail::NONE)?;
            // Only after the fork has landed: until then this harness is still
            // speaking the old prompt, and a `self.prefix` that ran ahead of the
            // transcript would make every later turn build the wrong bytes.
            self.speak(next, next_id);
            Ok(ReseatReport {
                fork,
                summary_turn: outcome,
                gained: after.difference(&before).cloned().collect(),
                lost: before.difference(&after).cloned().collect(),
                grew: grew.clone(),
                grew_how: grew_how.clone(),
                summary_cost_micros,
                // A summarising re-seat is not a carry the operator's words can ride: it pays a
                // summary turn, and a prompt sent during it is the next turn's own.
                riding: 0,
            })
        })();
        let _ = self.end_compaction_cancel(watch, previous);
        self.compacting = false;
        out
    }

    /// What a compaction's record stands on, recorded where both halves are: the bodies are in the
    /// spill store under these ids, the next fork writes their map under the record, and `recall`
    /// answers from the same ids. One call, so the map and the tool cannot disagree about an id.
    pub fn note_evicted(&mut self, units: &[letibot_turn::evict::Unit]) {
        self.recall.remember(units.iter().map(|u| {
            (
                u.id.clone(),
                letibot_tools::Evicted {
                    kind: u.tool.clone(),
                    named: u.named.clone(),
                    bytes: u.bytes,
                },
            )
        }));
        // Appended, not assigned: one fold's base carries two maps - what the summary turn was not
        // shown, and the bodies the fold itself had to cut to fit - and the second was erasing the
        // first, which is a map that stops accounting for what is missing.
        self.recall_map.extend_from_slice(units);
    }

    /// The rows still owed, as text: what an eviction may not take a body from.
    pub(crate) fn plan_rows(&self) -> Vec<String> {
        self.todos
            .snapshot()
            .iter()
            .filter(|r| {
                use letibot_tokencore::store::TodoStatus;
                matches!(r.status, TodoStatus::Pending | TodoStatus::InProgress)
            })
            .map(|r| r.content.clone())
            .collect()
    }

    /// What this compaction could pin, as the host scores it: the project's `AGENTS.md` first, then the
    /// rows still open. The text rides beside the candidate because only the host reads it - a layer pins
    /// an id, and `compact::Answer::validate` refuses one this list does not hold.
    fn compaction_candidates(&self) -> Vec<(letibot_plugin::compact::Candidate, String)> {
        let mut out = Vec::new();
        // Through the session's own backend: a placed session's `AGENTS.md` is on that host, and the
        // daemon's read of the local path would be a tree the session cannot see.
        let reader =
            crate::standing_notes::Reader::new(&*self.runtime.backend, &self.cfg.workspace);
        let agents = ["AGENTS.md", "agents.md", "Agents.md"]
            .iter()
            .map(|name| reader.root().join(name))
            .find_map(|path| reader.read(&path));
        if let Some(text) = agents.filter(|text| !text.trim().is_empty()) {
            out.push((
                letibot_plugin::compact::Candidate {
                    id: "agents_md".to_string(),
                    kind: "agents_md".to_string(),
                    tokens: pin_tokens(&text),
                    score: 1.0,
                },
                text,
            ));
        }
        for (i, row) in self.plan_rows().iter().enumerate() {
            out.push((
                letibot_plugin::compact::Candidate {
                    id: format!("row:{}", i + 1),
                    kind: "row".to_string(),
                    tokens: pin_tokens(row),
                    score: 0.9,
                },
                row.clone(),
            ));
        }
        out
    }

    /// The record's template when a `compact_` layer answers, and whether the session goes on after
    /// it. `None` is the harness's own. When and how big stay the wall's; a pin past the pin budget
    /// is cut and the cut said.
    fn ask_the_compactor(
        &self,
        budget: &letibot_turn::SummaryBudget,
    ) -> Option<(letibot_turn::Template, letibot_plugin::compact::After)> {
        let host = self.plugin_host()?;
        // Asked before the candidates are read: a session with no layer must not pay a read of the
        // project's `AGENTS.md` at every compaction.
        if !host.answers(letibot_plugin::compact::HOOK) {
            return None;
        }
        let candidates = self.compaction_candidates();
        let input = letibot_plugin::compact::Input {
            v: letibot_plugin::V,
            sections: letibot_turn::Template::headings(),
            candidates: candidates.iter().map(|(c, _)| c.clone()).collect(),
            budget: letibot_plugin::compact::Budget {
                summary_tokens: budget.tokens,
                pinned_tokens: budget.pinned(),
            },
        };
        let answer = host.compact(&self.hub, &input)?;
        let pins = answer.fit(&input, input.budget.pinned_tokens);
        if let Some(said) = pins.cut_said() {
            self.hub.warn("compaction_pin_cut", said);
        }
        Some((
            letibot_turn::Template {
                sections: answer.kept_sections(&input).to_vec(),
                extra: answer.extra_instruction.clone(),
                pinned: pins
                    .kept
                    .iter()
                    .filter_map(|pin| {
                        candidates
                            .iter()
                            .find(|(c, _)| c.id == pin.id)
                            .map(|(_, text)| (pin.id.clone(), text.clone()))
                    })
                    .collect(),
            },
            answer.after,
        ))
    }

    /// Compaction is one summary turn appended to the conversation itself, unless the conversation arrived with
    /// no room to hold one. OVERRUN is arriving over the budget: then the history is summarised somewhere else,
    /// at 200-375 tok/s, which is ten minutes of silence on a local server, and a clean fold a cloud can afford.
    fn compact_by_folding(
        &mut self,
        items: &[TranscriptItem],
        split: usize,
        ceiling: usize,
        sink: &mut CapturingSink,
    ) -> Result<(Harvest, Vec<TranscriptItem>, Option<TailSplit>), HarnessError> {
        let split = letibot_turn::whole_calls_from(items, split);
        let prefix = self.prefix.clone();
        let scratch = format!("{}#overrun", self.transcript_id);
        let system = self.provider_system();
        let answerer = Self::answerer(
            &self.provider,
            &self.prefix,
            &system,
            self.session.late_items(),
        );
        let rows = self.plan_rows();
        // Where the evicted bodies go: the session's own spill store, which is the store `recall`
        // reads. Cloned out of `self` first, because the summary turn needs `self.engine` mutably.
        let runtime = self.runtime.clone();
        let harvest = summarise_first_half(
            &mut self.engine,
            &prefix,
            &scratch,
            items,
            split,
            &rows,
            &Spilled(&*runtime.spiller.store),
            sink,
            &answerer,
            self.cfg.scale(),
            ceiling,
        )
        .map_err(HarnessError::Turn)?;
        Ok((
            harvest,
            items[split..].to_vec(),
            tail_split_of(items, split),
        ))
    }

    fn compact_inner(&mut self, fold: crate::wall::Fold) -> Result<CompactReport, HarnessError> {
        // A compaction is a summary, and a summary is a side call even inside a turn somebody is
        // sitting in front of: it waits on the model too, but nobody is waiting for ITS answer.
        let _side = self.a_side_call();

        // A compaction re-seats: it is already forking onto a fresh transcript and paying a new prefix's cold
        // prefill, so carrying the tool list this daemon seats NOW is free - and not carrying it made `/compact`
        // then `/reseat` two summaries instead of one. `None` when the seated prompt is the one being spoken.
        let reseat = self.reseat_target()?;

        let prefix_tokens = self.session.prompt_prefix_len() as u64;
        // Stored chunk records first: a base composed from them needs no summary turn.
        if let Some(report) = self.compose_from_chunks(reseat.clone(), prefix_tokens)? {
            return Ok(report);
        }
        let rows = self.plan_rows();

        // Ledger units, and the window of the model that RUNS the fold. After a switch the standing
        // ratio is the one the session LEFT, so the plan this makes can be over the door's own
        // `n_ctx`; such a door answers with its two numbers, and the loop re-plans by them.
        let mut window = fold_budget(&self.cfg);
        let mut tried: u32 = 0;
        let mut said = DoorSay::default();
        loop {
            tried += 1;
            match self.fold_at(
                fold,
                reseat.clone(),
                prefix_tokens,
                &rows,
                window,
                said.window,
            ) {
                Ok(report) => return Ok(report),
                Err(e) => match self.note_fold_refusal(&e, window, tried, &mut said) {
                    Some(next) => window = next,
                    None => return Err(e),
                },
            }
            // The refused attempt evicted bodies into a map describing a fork that never landed,
            // and the retry evicts its own slice; the map a later fork writes is that one's.
            self.recall_map.clear();
        }
    }

    /// What a fold's failure says about the next attempt: `Some(window)` to plan again under a
    /// smaller one, `None` to give up and hand the failure back. A door refusing for length is the
    /// only authority on its own window, so its two numbers set the next plan.
    fn note_fold_refusal(
        &mut self,
        e: &HarnessError,
        window: u64,
        tried: u32,
        said: &mut DoorSay,
    ) -> Option<u64> {
        let Some(refusal) = super::turns::context_refusal_of(e) else {
            if said.refused {
                self.say_no_room(tried, said.window);
                // One give-up sentence per compaction, whatever else comes after it.
                said.refused = false;
            }
            return None;
        };
        said.refused = true;
        said.window = refusal.limit.or(said.window);
        // The refusal names the door's tokens; the fold's window and the next plan are in ledger
        // units, which on a byte ledger are not tokens at all. Convert once before planning.
        let in_ledger = super::turns::ContextLengthRefusal {
            requested: refusal.requested.map(|n| self.fold_ledger_for_door(n)),
            limit: refusal.limit.map(|n| self.fold_ledger_for_door(n)),
            prompt: None,
        };
        let cap = self.fold_ledger_for_door(fold_output_cap(&self.cfg));
        let next = fold_window_after_refusal(window, in_ledger, cap);
        let Some(next) = next.filter(|_| tried < MAX_FOLD_ATTEMPTS) else {
            self.say_no_room(tried, said.window);
            said.refused = false;
            return None;
        };
        let named = |n: Option<u64>| n.map(|n| n.to_string()).unwrap_or_else(|| "-".into());
        let (next_shown, window_shown) = (self.fold_shown(next), self.fold_shown(window));
        self.hub.warn(
            "fold_refused_smaller",
            format!(
                "the door refused the fold's prompt for length (it counted {}, its window is {}), \
                 so the fold is planned again under {} token(s) instead of {} - the window of the \
                 model that runs it, not the one the resident count was taken on.",
                named(refusal.requested),
                named(refusal.limit),
                next_shown,
                window_shown
            ),
        );
        Some(next)
    }

    /// The fold is over: this door cannot hold it, and nothing was compacted. Said once per
    /// compaction, by the attempt that stopped asking.
    fn say_no_room(&mut self, tried: u32, door: Option<u64>) {
        let window = match door {
            Some(d) => format!("{d} token(s)"),
            None => "not one this fold can plan inside".to_string(),
        };
        self.hub.warn(
            "fold_refused_no_room",
            format!(
                "the fold asked {} time(s) and stopped: the door's window is {} and no plan this \
                 side of it fits. Nothing was compacted and the conversation is as it was. What \
                 helps is a model with a larger window, or a larger -c on the server that answers \
                 this one.",
                tried, window
            ),
        );
    }

    /// The fold, planned against `window` in ledger units: every plan below reads it as the window
    /// the folding model has. `door_window` is that window in the door's OWN tokens when a refusal
    /// has named it, so a plan after a refusal is sized by the number that refused the last one.
    /// Split out of `compact_inner` so a refusal can re-plan it against a smaller one; nothing here
    /// decides whether to run again.
    fn fold_at(
        &mut self,
        fold: crate::wall::Fold,
        reseat: Option<(StablePrefix, String)>,
        prefix_tokens: u64,
        rows: &[String],
        window: u64,
        door_window: Option<u64>,
    ) -> Result<CompactReport, HarnessError> {
        let mut sink = CapturingSink::new(self.hub.clone());
        // What the next turn needs, in the same units: the wall a fold has to get under. Off THIS
        // window, so an attempt the door cut down reserves against the number that cut it.
        let headroom = crate::config::headroom_of(window);

        // Before anything is planned or a prompt is built, every body over the fold ceiling
        // stands as the stub `recall` reaches it by. The planner reads the CLIPPED history sized as
        // the fold will carry it, so an old store's giant row costs its stub and never its stored
        // size; the fold's own prompt reads the same items.
        let ceiling = letibot_turn::fold_item_ceiling(window);
        let clipped = letibot_turn::evict::clip_oversized(
            &self.session.items,
            ceiling,
            &Spilled(&*self.runtime.spiller.store),
        );
        let clipped_any = !clipped.units.is_empty();
        let items = clipped.items;
        let per_item = self.fold_sizes(&items);

        // The fold the controller named. The ordinary one is the fold the size calls for; the sliced fold is the
        // two-half plan asked for by NAME, since a history that fits one summary call never reaches it by size.
        // A history holding a body the fold had to clip cannot be folded in place - the in-place summary
        // reads the session itself, whose ledger still holds that body - so it takes the off-to-the-side
        // fold, whose prompt is built from the clipped items.
        use crate::wall::Fold;
        let smaller = fold == Fold::SmallerTail;
        let plan = if fold == Fold::Sliced || clipped_any {
            plan_cut(&per_item, prefix_tokens, window)
        } else {
            // The thought the summary turn may spend before its record, in ledger units like the rest.
            let thinking = match self.cfg.scale() {
                Some((ledger, door)) if ledger > 0 && door > 0 => {
                    letibot_turn::SUMMARY_REASONING_TOKENS * ledger / door
                }
                _ => {
                    letibot_turn::SUMMARY_REASONING_TOKENS
                        * crate::config::ledger_ids_a_token(self.engine.vocab().is_bytes())
                }
            };
            letibot_turn::plan_overrun_beside(&per_item, prefix_tokens, window, thinking)
        };
        // What the in-place summary turn is asked for, should the plan keep it in place: the record's
        // budget, sized by the window's own arithmetic. Decided before the plan is judged, because
        // the gate below holds back the cap this budget is sent with.
        let budget = letibot_turn::summary_budget(
            window,
            prefix_tokens,
            headroom,
            prefix_tokens + per_item.iter().sum::<u64>(),
        );
        // The door's own count decides whether the whole conversation is sent in place: a summary
        // turn asks for its record on top of the conversation, and a door whose window the plan only
        // believes it knows refuses it. Known not to fit, the fold is cut from the start - the
        // two-half plan or the rolling one build their prompts to the door's numbers. Held back is
        // what the turn is SENT, this budget's cap: a fold the window's arithmetic admitted in place
        // stays there.
        let plan = if plan == OverrunPlan::NotOverrun
            && !self.door_holds(
                prefix_tokens,
                door_window,
                self.sent_len(),
                u64::from(letibot_turn::summary_output_tokens(Some(&budget)))
                    + letibot_turn::compaction::ASK_ROOM,
            ) {
            plan_cut(&per_item, prefix_tokens, window)
        } else {
            plan
        };
        match plan {
            // The ordinary path, and the one that runs almost always.
            OverrunPlan::NotOverrun => {
                // The tail is planned from the history as it stands BEFORE the summary turn, and that is not a
                // detail: the turn appends its instruction and its answer to this session, and a tail that could reach
                // those would put the question and its answer into the record that replaces them.
                let items: Vec<TranscriptItem> = self.session.items.clone();
                // Who answers picks the tail's rule: a remote model's quarter clamped to opencode's bounds,
                // a local or self-hosted model's share of its own window. Read once below by three plans,
                // through `cloud_cache()` - the one predicate that knows a self-hosted door is local.
                let remote = self.cloud_cache();
                // The room a fold's verbatim tail may spend: the number `plan_fold` plans against
                // itself, halved where the smaller-tail fold halves its budget.
                let fold_room = {
                    let room = letibot_turn::fold_tail_room(window, prefix_tokens, headroom);
                    if smaller { room / 2 } else { room }
                };
                // The first choice when a remote backend can afford it: the fold is the cleanest of the three
                // strategies, and what it costs is the cache. Asked with the door's own reserve and not the window's, so
                // a resumed session does not have the whole history summarised down to a 15,000-token tail.
                let raw_fold = self
                    .cloud_cache()
                    .then(|| plan_fold(&per_item, prefix_tokens, window, headroom))
                    .flatten()
                    .map(|split| {
                        if smaller {
                            smaller_tail(&per_item, prefix_tokens, window, split)
                        } else {
                            split
                        }
                    });
                // The tail's budget, halved by the smaller-tail fold, and the local rule's own reason when it
                // allowed none: no window to size a tail to, or one too small for prefix, record, tail and a
                // turn. A local model's window is its `n_ctx`, so the tail is room between folds, not VRAM added.
                // The SHARE is the session's door's (`Config::tail_share_per_mille`): smaller on a door the
                // operator runs, where the base is prefilled cold and the tail is their seconds.
                let (tail_allowance, mut no_tail): (Option<u64>, Option<&'static str>) = if remote {
                    (Some(tail_budget(window)), None)
                } else {
                    match letibot_turn::tail_budget_with_share(
                        Some(window),
                        prefix_tokens,
                        headroom,
                        self.cfg.tail_share_per_mille(),
                    ) {
                        Some(b) => (Some(b), None),
                        None => (None, Some(local_no_tail_because(Some(window)))),
                    }
                };
                let tail_allowance = tail_allowance.map(|b| if smaller { b / 2 } else { b });
                // The tail the ordinary path would carry, planned BEFORE the scores: where it starts
                // is the bound they are asked for. `keep` only ever moves a start earlier, so a score
                // at or past the newest of these two is never read - and scoring it is one forward
                // pass per item on this box, with no provider call anywhere in it.
                let mut tail_plan =
                    tail_allowance.map_or(TailPlan::None, |b| plan_tail(&items, &per_item, b));
                // The work in hand, scored against the old half. With the second tier on, an
                // old exchange that is about a row on the board is kept whole instead of
                // summarised; mode `off` scores nothing and both plans below stay as they were.
                let tier = self.cfg.tier();
                // Nothing either plan could keep verbatim means no score is ever read: a window that
                // allows no tail and a fold that will not run keep nothing.
                let upto = match (raw_fold, tail_plan.from()) {
                    (None, None) => 0,
                    (fold, tail) => fold.into_iter().chain(tail).max().unwrap_or(items.len()),
                };
                let relevant = crate::compaction_relevance::scores(
                    &items,
                    &self.todos.snapshot(),
                    tier.as_ref(),
                    upto,
                );
                let folded = raw_fold
                    .map(|split| match &relevant {
                        Some(scores) => crate::compaction_relevance::keep(
                            &items, &per_item, split, fold_room, scores,
                        ),
                        None => split,
                    })
                    // A door that has named its window does not hold the first half: the rolling
                    // plan builds its prompts to the door's numbers instead.
                    .filter(|split| {
                        self.first_half_holds(prefix_tokens, door_window, &per_item, *split)
                    })
                    // The residue, before a turn is spent on it: a fold that keeps so much
                    // verbatim that the wall is still there has freed nothing.
                    .and_then(|split| {
                        fold_split_with_room(split, &per_item, prefix_tokens, window, headroom)
                    });
                if let Some(fold) = folded {
                    let split = fold.split;
                    self.hub.warn(
                        "compacting",
                        format!("at the wall: {}", fold.said(per_item.len())),
                    );
                    let (harvest, tail, tail_split) =
                        self.compact_by_folding(&items, split, ceiling, &mut sink)?;
                    // What the record stands on: the bodies are in the store under these ids, and the
                    // next fork writes their map under the record it carries.
                    self.note_evicted(&harvest.units);
                    // The fold's summary ran in a scratch transcript, so its outcome is built here rather than coming
                    // back from `run_summary_turn`: none of this session's own prefix was reused and no tokens were served
                    // from its cache. The overrun arm builds the same record.
                    let outcome = CompactionOutcome {
                        turn_id: format!("{}#overrun", self.transcript_id),
                        summary: harvest.summary,
                        tool_calls: harvest.tool_calls,
                        truncated: harvest.truncated,
                        cached_tokens: 0,
                        reusable: 0,
                        generated_tokens: 0,
                        budget: None,
                        fidelity: None,
                    };
                    let because = if tail.is_empty() { "" } else { "fold" };
                    if self.engine.cancel_requested() {
                        return Err(HarnessError::Turn(letibot_turn::TurnFailure::Cancelled));
                    }
                    let fork = self.fork_to_summary(
                        &outcome,
                        reseat.as_ref().map(|(p, _)| p),
                        reseat.as_ref().map(|(_, id)| id.as_str()),
                        ForkTail {
                            items: &tail,
                            split: tail_split,
                            because,
                        },
                    )?;
                    let (gained, lost) = self.adopt_reseat(reseat);
                    return Ok(CompactReport {
                        fork,
                        summary_turn: outcome,
                        gained,
                        lost,
                        // The scratch summary went to a `NullSink`; nobody saw it.
                        summary_was_streamed: false,
                        summary_cost_micros: None,
                    });
                }
                let mut ladder = letibot_http::retry::Ladder::new(
                    letibot_http::retry::Policy::new(self.cfg.http_retries),
                );
                // The smaller-tail fold halved the allowance above; the rest of the plan is the same.
                //
                // Where the tail starts, kept apart from the items themselves: every judgement
                // below compares the base's own count, and the plan is what moved by then.
                let tail_from: Option<usize> = tail_plan.from().map(|from| {
                    // A WHOLE-exchange tail may take in an old exchange that is about the plan; a
                    // split one already starts inside the newest exchange, and its `dropped` count
                    // is what the fork discloses, so nothing is moved there.
                    match (&relevant, &tail_plan) {
                        (Some(scores), TailPlan::Whole { .. }) => {
                            let allowance =
                                tail_allowance.expect("a plan was made under an allowance");
                            crate::compaction_relevance::keep(
                                &items, &per_item, from, allowance, scores,
                            )
                        }
                        _ => from,
                    }
                });
                // The kept items' own ledger rows are read off the history as it stands BEFORE the
                // summary turn: the turn appends to this session, and an index taken after it would
                // name rows the tail does not hold.
                let mut tail: Vec<TranscriptItem> = tail_from
                    .map(|from| items[from..].to_vec())
                    .unwrap_or_default();
                // The same items' own ledger rows: what each of them costs the request that carries
                // it, which is the only arithmetic a fold may be judged on.
                let mut kept: Vec<u64> = tail_from
                    .map(|from| per_item[from..].to_vec())
                    .unwrap_or_default();
                // An item too large to keep verbatim is never kept at its own size AND never
                // dropped: a body bigger than the whole allowance is the tool result the turn is
                // inside, and `plan_tail` can only refuse it (`None`) or leave it out of a split
                // tail. The newest exchange is taken from its boundary instead, and the largest
                // bodies in it stand as one-line stubs the record's map names, `recall` reads them
                // back. Nothing here is silent: the stub says its size and the row says the cut.
                let mut cut = Cut::default();
                if let Some(allowance) = tail_allowance {
                    let start = items
                        .iter()
                        .rposition(|i| {
                            matches!(
                                i,
                                TranscriptItem::User { .. } | TranscriptItem::Notice { .. }
                            )
                        })
                        .unwrap_or(0);
                    let huge = per_item
                        .get(start..)
                        .unwrap_or_default()
                        .iter()
                        .any(|t| *t > allowance);
                    if huge {
                        let start = letibot_turn::whole_calls_from(&items, start);
                        let was = per_item[start..].to_vec();
                        let kept_items = items[start..].to_vec();
                        let (evicted, new_kept) = {
                            let vocab = self.engine.vocab();
                            let store = &*self.runtime.spiller.store;
                            let recount = |at: usize, stub: &str| -> u64 {
                                let body = match &kept_items[at] {
                                    TranscriptItem::ToolResult { payload, .. } => payload.as_str(),
                                    _ => "",
                                };
                                was[at]
                                    .saturating_sub(counted(vocab, body))
                                    .saturating_add(counted(vocab, stub))
                            };
                            let evicted = letibot_turn::evict::shrink(
                                &kept_items,
                                &was,
                                allowance,
                                &recount,
                                &Spilled(store),
                            );
                            let new_kept: Vec<u64> = (0..kept_items.len())
                                .map(|at| match (&kept_items[at], &evicted.items[at]) {
                                    (
                                        TranscriptItem::ToolResult { payload: old, .. },
                                        TranscriptItem::ToolResult { payload: new, .. },
                                    ) if old != new => recount(at, new),
                                    _ => was[at],
                                })
                                .collect();
                            (evicted, new_kept)
                        };
                        cut.bodies = evicted.units.len();
                        cut.freed = was.iter().sum::<u64>() - new_kept.iter().sum::<u64>();
                        self.note_evicted(&evicted.units);
                        tail = evicted.items;
                        kept = new_kept;
                        tail_plan = TailPlan::Whole {
                            from: start,
                            tokens: kept.iter().sum(),
                            exchanges: items[start..]
                                .iter()
                                .filter(|i| {
                                    matches!(
                                        i,
                                        TranscriptItem::User { .. } | TranscriptItem::Notice { .. }
                                    )
                                })
                                .count()
                                .max(1),
                        };
                    }
                }
                // The floor of the base this fold can leave, judged before a summary turn is spent on
                // it: the prefix, the shortest record worth writing, the map, the facts and the kept
                // items against the target. A tail that alone sits at the wall is cut now, and a base
                // over the target with nothing kept is refused here with the numbers.
                let target = window.saturating_sub(headroom);
                let facts_tokens = facts_tokens(self.engine.vocab(), &self.harness_facts());
                let map = map_tokens(self.engine.vocab(), &self.recall_map);
                let beside = prefix_tokens
                    .saturating_add(self.shortest_record())
                    .saturating_add(map)
                    .saturating_add(facts_tokens);
                let mut kept_tail = KeptTail {
                    items: tail,
                    sizes: kept,
                    plan: tail_plan,
                    cut,
                };
                if beside.saturating_add(kept_tail.sizes.iter().sum::<u64>()) > target {
                    let (fitted, dropped) = self.fit_the_tail(
                        &items,
                        &per_item,
                        kept_tail,
                        target.saturating_sub(beside),
                    );
                    kept_tail = fitted;
                    if dropped {
                        no_tail = Some("window_too_small");
                    }
                    let floor = prefix_tokens
                        .saturating_add(self.shortest_record())
                        .saturating_add(map_tokens(self.engine.vocab(), &self.recall_map))
                        .saturating_add(facts_tokens)
                        .saturating_add(kept_tail.sizes.iter().sum::<u64>());
                    if floor > target {
                        let (floor_shown, target_shown, prefix_shown) = (
                            self.fold_shown(floor),
                            self.fold_shown(target),
                            self.fold_shown(prefix_tokens),
                        );
                        return Err(HarnessError::Setup(format!(
                            "this fold cannot get the session under the wall: with nothing kept \
                             verbatim and the shortest record worth writing, the base is {floor_shown} \
                             token(s) of the {target_shown} the next turn needs (the prompt's prefix \
                             alone is {prefix_shown}), so no summary turn was spent on it. Nothing \
                             was compacted. What helps is a larger --context-window if the server \
                             has one, a shorter --system, or fewer seated tools."
                        )));
                    }
                }
                let KeptTail {
                    items: mut tail,
                    sizes: mut kept,
                    plan: mut tail_plan,
                    mut cut,
                } = kept_tail;
                // What this record is asked for: a size, and the facts the tail already carries, so a
                // record is not sent back for something the new base holds verbatim. The budget was
                // sized above, off the same `prefix + items` the overrun arithmetic compared.
                let carried = letibot_turn::carried_text(&tail);
                // A layer chooses what the record carries, before the summary turn is asked. A
                // `wait` takes back the mark the fork would otherwise leave - the session does not go
                // on by itself, so the turn that follows is not one after a compaction.
                let asked = self.ask_the_compactor(&budget);
                self.folded = asked
                    .as_ref()
                    .map(|(_, after)| *after == letibot_plugin::compact::After::Continue)
                    .unwrap_or(true);
                let ask = letibot_turn::SummaryAsk {
                    budget,
                    carried: &carried,
                    template: asked.as_ref().map(|(template, _)| template),
                };
                let mark = self.session.items.len();
                let witness = self.session.witness().cloned();
                // Built here, not before the tail: the answerer holds the provider and the prompt,
                // and a body cut before the summary turn needs the harness mutably.
                let system = self.provider_system();
                let answerer = Self::answerer(
                    &self.provider,
                    &self.prefix,
                    &system,
                    self.session.late_items(),
                );
                let ran = Self::run_summary_turn(
                    &mut self.engine,
                    &mut self.session,
                    &mut sink,
                    &mut ladder,
                    &super::comeback::SummaryDoor::new(
                        &answerer,
                        &self.hub,
                        self.provider.as_deref(),
                        &self.cfg,
                    ),
                    Some(&ask),
                    self.cfg.scale(),
                );
                // The summary turn appends through the engine, not through `reconcile`, so nothing
                // walked the rows it left: the census is restated here, and again by a refusal,
                // which takes those rows back.
                self.restate_footprint();
                let (outcome, summary_cost_micros) = match ran {
                    Ok(ran) => ran,
                    Err(e) => {
                        // A door that refused this prompt for length is answered by the smaller plan
                        // the refusal makes possible, not by these rows: the retry re-plans from the
                        // history as it stood, and a leftover instruction spends the room it seeks.
                        if super::turns::context_refusal_of(&e).is_some() {
                            letibot_turn::undo_refused_summary(&mut self.session, mark, witness);
                            self.restate_footprint();
                        }
                        return Err(e);
                    }
                };
                if outcome.tool_calls > 0 {
                    self.refuse_the_summary(mark, witness, outcome.tool_calls);
                    return Err(HarnessError::Setup(format!(
                        "the summary turn proposed {} tool call(s); a summary is a record, \
                         not an action, so nothing was compacted. The conversation is as it \
                         was; try again.",
                        outcome.tool_calls
                    )));
                }
                // The record may run past the room its cap reserved for it, and the fold is judged
                // on the request it PRODUCES rather than on what it removed: the prefix (system,
                // tools, standing notes), the record's own row and every kept item's ledger row,
                // against the window less the reserve every other fold decision uses. A fold that
                // does not fit is not declared until it has cut what it can.
                //
                // The judgement is in LEDGER tokens, which is what `per_item` and the ledger hold;
                // `window` is `planning_window`, the same window converted the same way. The map is
                // read again after the rungs: a body they stub adds its line to it.
                let record: u64 = (mark..self.session.items.len())
                    .filter(|&i| matches!(self.session.items[i], TranscriptItem::Assistant { .. }))
                    .map(|i| {
                        self.session
                            .ledger
                            .item_tokens(i)
                            .map(|t| t.len() as u64)
                            .unwrap_or(0)
                    })
                    .sum();
                let beside = prefix_tokens
                    .saturating_add(record)
                    .saturating_add(map)
                    .saturating_add(facts_tokens);
                let mut base = beside.saturating_add(kept.iter().sum::<u64>());
                if base > target {
                    let (fitted, dropped) = self.fit_the_tail(
                        &items,
                        &per_item,
                        KeptTail {
                            items: tail,
                            sizes: kept,
                            plan: tail_plan,
                            cut,
                        },
                        target.saturating_sub(beside),
                    );
                    let KeptTail {
                        items: t,
                        sizes: k,
                        plan: p,
                        cut: c,
                    } = fitted;
                    tail = t;
                    kept = k;
                    tail_plan = p;
                    cut = c;
                    if dropped {
                        no_tail = Some("window_too_small");
                    }
                    base = prefix_tokens
                        .saturating_add(record)
                        .saturating_add(map_tokens(self.engine.vocab(), &self.recall_map))
                        .saturating_add(facts_tokens)
                        .saturating_add(kept.iter().sum::<u64>());
                }
                let judged = Judged { base, target, cut };
                if self.engine.cancel_requested() {
                    letibot_turn::undo_refused_summary(&mut self.session, mark, witness.clone());
                    self.restate_footprint();
                    return Err(HarnessError::Turn(letibot_turn::TurnFailure::Cancelled));
                }
                // The fork's tail: the same plan the record was measured against - and after an overshoot, the
                // one planned under the record's real size, by which the fidelity line may over-count.
                let mut fork = self.fork_to_summary(
                    &outcome,
                    reseat.as_ref().map(|(p, _)| p),
                    reseat.as_ref().map(|(_, id)| id.as_str()),
                    ForkTail {
                        split: tail_plan.split(),
                        because: tail_because(&tail_plan, !items.is_empty(), no_tail),
                        items: &tail,
                    },
                )?;
                // The base as the LEDGER counts it, which is the number the estimate in the row is
                // built on: the decision above was made on the arithmetic, and this is what the
                // arithmetic produced. One value, so the row and the wall cannot disagree.
                fork.judged = Some(Judged {
                    base: self.session.prompt_len() as u64,
                    ..judged
                });
                let (gained, lost) = self.adopt_reseat(reseat);
                Ok(CompactReport {
                    fork,
                    summary_turn: outcome,
                    gained,
                    lost,
                    // The summary turn ran as the progress line, so the record is published with
                    // the report, where a head folds it.
                    summary_was_streamed: false,
                    summary_cost_micros,
                })
            }

            OverrunPlan::Hopeless {
                prefix_tokens,
                window,
            } => {
                let (prefix_shown, window_shown) =
                    (self.fold_shown(prefix_tokens), self.fold_shown(window));
                Err(HarnessError::Setup(format!(
                    "this session's PROMPT is {prefix_shown} token(s) of a {window_shown} token \
                     window, so no summary of the conversation can make room however short it \
                     is. Message zero is the system prompt and the tool schemas, and compaction \
                     never rewrites it. What helps is a larger --context-window if the server \
                     has one, a shorter --system, or fewer seated tools. Nothing was compacted."
                )))
            }

            OverrunPlan::Cut { .. } => {
                // A cloud provider is the affordable case. `tail_split` is carried out of the arms with the tail: the
                // fold splits halfway BY TOKENS, so it can start mid-exchange without anybody deciding that, and such a
                // tail opens with an answer to a question that is no longer present.
                let (harvest, tail, tail_split) = if self.cloud_cache() {
                    // The reserve is the door's, not the window's: a history that fits only by spending `headroom()` is
                    // one this arm was asked about. The sliced fold skips the verbatim half, which is what the gentler
                    // folds were measured leaving at the wall.
                    let split = (fold != Fold::Sliced)
                        .then(|| plan_fold(&per_item, prefix_tokens, window, headroom))
                        .flatten()
                        // A history the fold had to clip fits after clipping, so the ordinary fold
                        // declines it: the operator asked for a compaction and the first half still
                        // folds, keeping the tail. Both halves are checked by the split itself.
                        .or_else(|| {
                            clipped_any
                                .then(|| plan_fold_split(&per_item, prefix_tokens, window))
                                .flatten()
                        })
                        .map(|split| {
                            if smaller {
                                smaller_tail(&per_item, prefix_tokens, window, split)
                            } else {
                                split
                            }
                        })
                        // And the same residue test: a tail that alone sits at the wall frees
                        // nothing, and this arm's answer is the record with no tail at all.
                        .and_then(|split| {
                            fold_split_with_room(split, &per_item, prefix_tokens, window, headroom)
                        })
                        // A door that has named its window and does not hold the first half: the
                        // rolling plan below builds its prompts to the door's numbers.
                        .filter(|chosen| {
                            self.first_half_holds(
                                prefix_tokens,
                                door_window,
                                &per_item,
                                chosen.split,
                            )
                        });
                    match split {
                        Some(chosen) => {
                            let split = chosen.split;
                            self.hub.warn(
                                "compacting",
                                format!("over budget: {}", chosen.said(per_item.len())),
                            );
                            self.compact_by_folding(&items, split, ceiling, &mut sink)?
                        }
                        // No workable fold from the two-half plan: the history is longer than the
                        // two windows that plan can read, so it is rolled instead.
                        None => {
                            let rolling =
                                rolling_plan(&items, &per_item, prefix_tokens, window, |n| {
                                    self.fold_shown(n)
                                })?;
                            let h = self.fold_by_rolling(
                                &items,
                                &per_item,
                                &rolling,
                                rows,
                                ceiling,
                                &mut sink,
                                door_window,
                            )?;
                            (h, Vec::new(), None)
                        }
                    }
                } else {
                    // The rolling plan, asked for before the sentence that names it: the count on the
                    // progress line and the count in the announcement are this one number.
                    let rolling = rolling_plan(&items, &per_item, prefix_tokens, window, |n| {
                        self.fold_shown(n)
                    })?;
                    self.hub.warn(
                        "compacting",
                        format!(
                            "over budget with no room for a summary in place: summarising \
                             off to one side, over the whole history, in {} pass(es). Each pass \
                             is sent the record so far in front of the next slice, so the \
                             conversation between the oldest exchange and the newest is read \
                             rather than skipped. This takes minutes and the context count \
                             above does not move until it lands.",
                            rolling.n()
                        ),
                    );
                    let h = self.fold_by_rolling(
                        &items,
                        &per_item,
                        &rolling,
                        rows,
                        ceiling,
                        &mut sink,
                        door_window,
                    )?;
                    (h, Vec::new(), None)
                };

                // Both halves' units are in the store under their ids; the fork below writes their map.
                self.note_evicted(&harvest.units);

                let outcome = CompactionOutcome {
                    turn_id: format!("{}#overrun", self.transcript_id),
                    summary: harvest.summary,
                    tool_calls: harvest.tool_calls,
                    truncated: harvest.truncated,
                    cached_tokens: 0,
                    reusable: 0,
                    generated_tokens: 0,
                    budget: None,
                    fidelity: None,
                };
                // The overrun fold's own reason, not `plan_tail`'s: this tail was placed by arithmetic on the window,
                // halfway BY TOKENS. Empty when there is no tail at all, since a local overrun summarises both halves.
                let because = if tail.is_empty() { "" } else { "fold" };
                if self.engine.cancel_requested() {
                    return Err(HarnessError::Turn(letibot_turn::TurnFailure::Cancelled));
                }
                let fork = self.fork_to_summary(
                    &outcome,
                    reseat.as_ref().map(|(p, _)| p),
                    reseat.as_ref().map(|(_, id)| id.as_str()),
                    ForkTail {
                        items: &tail,
                        split: tail_split,
                        because,
                    },
                )?;
                let (gained, lost) = self.adopt_reseat(reseat);
                Ok(CompactReport {
                    fork,
                    summary_turn: outcome,
                    gained,
                    lost,
                    // The scratch summary went to a `NullSink`; nobody saw it.
                    summary_was_streamed: false,
                    summary_cost_micros: None,
                })
            }
        }
    }

    /// The tail made to fit `room` ledger tokens, by the rungs in order: a smaller share of the
    /// history verbatim under what the record really took (a plan that carries nothing is not taken -
    /// the bodies keep the exchange), then the largest kept bodies as one-line stubs the map names and
    /// `recall` reads back, the item itself staying, and last nothing verbatim. Judged once before the
    /// summary turn on the shortest record worth writing, and once after it on the record as written.
    /// Answers the tail as it now stands, and whether it was dropped.
    fn fit_the_tail(
        &mut self,
        items: &[TranscriptItem],
        per_item: &[u64],
        mut tail: KeptTail,
        room: u64,
    ) -> (KeptTail, bool) {
        if tail.sizes.iter().sum::<u64>() > room {
            let smaller = plan_tail(items, per_item, room);
            if let Some(from) = smaller.from() {
                tail.items = items[from..].to_vec();
                tail.sizes = per_item[from..].to_vec();
                tail.plan = smaller;
            }
        }
        if tail.sizes.iter().sum::<u64>() > room && !tail.items.is_empty() {
            let was = tail.sizes.clone();
            let (evicted, new_kept) = {
                let vocab = self.engine.vocab();
                let store = &*self.runtime.spiller.store;
                // One item's cost with `stub` standing where its body was: the row it has now, less
                // the body it carried and plus the stub, both counted with this session's own
                // vocabulary - the count the new base will be ledged at.
                let recount = |at: usize, stub: &str| -> u64 {
                    let body = match &tail.items[at] {
                        TranscriptItem::ToolResult { payload, .. } => payload.as_str(),
                        _ => "",
                    };
                    was[at]
                        .saturating_sub(counted(vocab, body))
                        .saturating_add(counted(vocab, stub))
                };
                let evicted =
                    letibot_turn::evict::shrink(&tail.items, &was, room, &recount, &Spilled(store));
                let new_kept: Vec<u64> = (0..tail.items.len())
                    .map(|at| match (&tail.items[at], &evicted.items[at]) {
                        (
                            TranscriptItem::ToolResult { payload: old, .. },
                            TranscriptItem::ToolResult { payload: new, .. },
                        ) if old != new => recount(at, new),
                        _ => was[at],
                    })
                    .collect();
                (evicted, new_kept)
            };
            tail.cut.bodies += evicted.units.len();
            tail.cut.freed += was.iter().sum::<u64>() - new_kept.iter().sum::<u64>();
            self.note_evicted(&evicted.units);
            tail.items = evicted.items;
            tail.sizes = new_kept;
        }
        if tail.sizes.iter().sum::<u64>() > room && !tail.items.is_empty() {
            // Nothing verbatim. The recent past is not carried at all, and the base says why - a
            // fold that cannot fit with a tail still has to open a base.
            tail.cut.tail_dropped = true;
            tail.items.clear();
            tail.sizes.clear();
            tail.plan = TailPlan::None;
            return (tail, true);
        }
        (tail, false)
    }

    /// The door a rolling fold reads, in the door's own tokens: its window as a refusal named it,
    /// else as the catalogue or the operator did, and how many ledger units one of its tokens is -
    /// the pair measured on THIS door, else the one carried across the switch, else the
    /// four-bytes-a-token rule. The fold replaces the pair with the door's own count as soon as it
    /// answers.
    fn fold_door(&self, prefix_tokens: u64, door_window: Option<u64>) -> letibot_turn::RollingDoor {
        let ledger_per_door = match self.cfg.scale() {
            Some((ledger, door)) if ledger > 0 && door > 0 => (ledger, door),
            _ => (
                crate::config::ledger_ids_a_token(self.engine.vocab().is_bytes()),
                1,
            ),
        };
        let window = match (door_window, self.cfg.context_window) {
            (Some(named), Some(configured)) => Some(named.min(configured)),
            (named, configured) => named.or(configured),
        };
        letibot_turn::RollingDoor {
            window: window.unwrap_or(u64::MAX),
            ledger_per_door,
            prefix_tokens,
        }
    }

    /// Whether the door is KNOWN to hold a request of `ledger` ledger units with a cap of `cap` of
    /// its own tokens. `false` only on the door's own numbers - its window and the pair the session
    /// measured on it - never on an estimate that could be wrong either way: a door whose window
    /// nobody knows holds anything, and the door itself says otherwise.
    fn door_holds(
        &self,
        prefix_tokens: u64,
        door_window: Option<u64>,
        ledger: u64,
        cap: u64,
    ) -> bool {
        self.fold_door(prefix_tokens, door_window)
            .holds(ledger, cap)
    }

    /// Whether the door is known to hold the two-half plan's first summary: that half of the
    /// history with the prompt, its ask and the cap a half is sent (`fold_output_cap`).
    fn first_half_holds(
        &self,
        prefix_tokens: u64,
        door_window: Option<u64>,
        per_item: &[u64],
        split: usize,
    ) -> bool {
        let first = prefix_tokens.saturating_add(per_item[..split].iter().sum::<u64>());
        let cap = fold_output_cap(&self.cfg) + letibot_turn::compaction::ASK_ROOM;
        self.door_holds(prefix_tokens, door_window, first, cap)
    }

    /// The rolling fold: the whole history read in passes, oldest first, each pass sized by the
    /// door's own count of the one before it (`letibot_turn::fold_rolling`). `rolling.n()` is the plan
    /// the fold opens with, for the progress line; `door_window` is the window a refusal named, in
    /// the door's tokens. A pass the door refuses is said and planned again from where it stood,
    /// never the fold from its first pass; one that cannot be made smaller, or a door still refusing
    /// past [`letibot_turn::MAX_PASS_REPLANS`], ends the fold with the numbers.
    #[allow(clippy::too_many_arguments)] // the door's two windows and the plan's three inputs are each its own fact
    fn fold_by_rolling(
        &mut self,
        items: &[TranscriptItem],
        per_item: &[u64],
        rolling: &letibot_turn::RollingPlan,
        rows: &[String],
        ceiling: usize,
        sink: &mut CapturingSink,
        door_window: Option<u64>,
    ) -> Result<Harvest, HarnessError> {
        let prefix_tokens = self.session.prompt_prefix_len() as u64;
        let scratch = format!("{}#overrun", self.transcript_id);
        let system = self.provider_system();
        let answerer = Self::answerer(
            &self.provider,
            &self.prefix,
            &system,
            self.session.late_items(),
        );
        let runtime = self.runtime.clone();
        let mut ladder = letibot_http::retry::Ladder::new(letibot_http::retry::Policy::new(
            self.cfg.http_retries,
        ));
        let measured = self.cfg.scale();
        let fold = letibot_turn::RollingFold {
            scratch_id: &scratch,
            items,
            per_item,
            door: self.fold_door(prefix_tokens, door_window),
            halves: rolling.n(),
            rows,
            ceiling,
        };
        let hub = self.hub.clone();
        let session = self.cfg.session_id.clone();
        let mut say = |said: letibot_turn::RollingSay| match said {
            letibot_turn::RollingSay::Refused {
                pass,
                requested,
                limit,
                replans,
            } => {
                hub.warn(
                        "fold_pass_refused",
                        format!(
                            "the door refused pass {pass} of the fold for length (it counted {}, its \
                             window is {}), so that pass is planned again under the door's own count \
                             - the {} pass(es) before it are kept. ({replans} of {} re-plan(s))",
                            requested.map(|n| n.to_string()).unwrap_or_else(|| "-".into()),
                            limit.map(|n| n.to_string()).unwrap_or_else(|| "-".into()),
                            pass.saturating_sub(1),
                            letibot_turn::MAX_PASS_REPLANS
                        ),
                    );
            }
            letibot_turn::RollingSay::Measured { pass, ledger, door } => {
                eprintln!(
                    "  {}: fold pass {pass}: the door counted {door} for {ledger} ledger token(s)",
                    session
                );
            }
        };
        fold_rolling(
            &mut self.engine,
            &self.prefix,
            fold,
            &Spilled(&*runtime.spiller.store),
            sink,
            &answerer,
            measured,
            &mut ladder,
            &mut say,
        )
        .map_err(|failed| self.rolling_failed(failed, &ladder))
    }

    /// Why a rolling fold stopped, in the daemon's words: the door's numbers when it refused a pass
    /// the fold could not make smaller, the window and the prefix when nothing was left for a slice,
    /// and the ladder's own account of an endpoint that failed for any other reason.
    fn rolling_failed(
        &self,
        failed: letibot_turn::RollingFailure,
        ladder: &letibot_http::retry::Ladder,
    ) -> HarnessError {
        use letibot_turn::RollingFailure;
        let named = |n: Option<u64>| n.map(|n| n.to_string()).unwrap_or_else(|| "-".into());
        match failed {
            RollingFailure::Refused {
                pass,
                requested,
                limit,
                ledger,
                cap,
                single,
                replans,
            } => {
                let detail = if single {
                    format!(
                        "the door refused pass {pass} of the fold for length (it counted {}, its \
                         window is {}), and the pass cannot be made smaller: one exchange of the \
                         history, {} ledger token(s) with the prompt and a cap of {cap}, does not \
                         fit. Nothing was compacted and the conversation is as it was. What helps \
                         is a model with a larger window, or a larger -c on the server that answers \
                         this one.",
                        named(requested),
                        named(limit),
                        self.fold_shown(ledger)
                    )
                } else {
                    format!(
                        "the door refused pass {pass} of the fold for length {replans} time(s) in a \
                         row (it counted {}, its window is {}), each plan sized by the numbers it \
                         gave the time before, so the fold stopped asking. Nothing was compacted \
                         and the conversation is as it was. What helps is a model with a larger \
                         window, or a larger -c on the server that answers this one.",
                        named(requested),
                        named(limit)
                    )
                };
                self.hub.warn("fold_refused_no_room", detail.clone());
                HarnessError::Setup(detail)
            }
            RollingFailure::NoRoom {
                window,
                prefix,
                carried,
            } => {
                let detail = format!(
                    "the door's window is {window} and the prompt's prefix ({}) with the record \
                     so far ({}) leaves nothing for a slice of the history, so no fold can be \
                     planned inside it. Nothing was compacted and the conversation is as it was. \
                     What helps is a model with a larger window, a shorter --system, or fewer \
                     seated tools.",
                    self.fold_shown(prefix),
                    self.fold_shown(carried)
                );
                self.hub.warn("fold_refused_no_room", detail.clone());
                HarnessError::Setup(detail)
            }
            RollingFailure::Mismatch { items, sized } => HarnessError::Setup(format!(
                "the fold was handed {items} item(s) of history and {sized} cost(s) for them, so no \
                 plan it makes is a plan of this history. Nothing was compacted; this is a fault in \
                 the daemon, not in the conversation."
            )),
            RollingFailure::Other(TurnFailure::Http(e)) => HarnessError::Endpoint {
                said: ladder.ending(&e),
                cause: e,
            },
            RollingFailure::Other(e) => HarnessError::Turn(e),
        }
    }

    /// The section of exact identifiers the harness writes under a record: read from the items,
    /// then the store's job rows and adjudication reasons for what the items lack.
    pub(crate) fn harness_facts(&self) -> String {
        let root = self.workspace().to_string_lossy();
        let mut facts = letibot_turn::SessionFacts::of(&self.session.items, Some(&root));
        if let Some(store) = self.store.as_ref() {
            for job in store.jobs(&self.cfg.session_id).unwrap_or_default() {
                facts.add_job(&job.handle, &job.state, &job.command);
            }
            for req in facts.unexplained_denials().to_vec() {
                if let Ok(Some(row)) = store.adjudication(&req)
                    && let Some(basis) = row.verdict_basis
                {
                    facts.explain_denial(&req, &basis);
                }
            }
        }
        facts.render(letibot_turn::FACTS_CAP_CHARS)
    }

    /// Take on a prompt the conversation now speaks: the bytes, the store's address for them, and the
    /// two claims about them - `base_system`, which the next stale check and base rebuild read, and
    /// `cfg.system`, which is what a reader asking the config is told. One method, so the three
    /// places a prompt moves cannot disagree about any of the three.
    fn speak(&mut self, prefix: StablePrefix, id: String) {
        self.prefix = prefix;
        self.prefix_id = id;
        self.base_system = self.prefix.system.clone();
        self.cfg.system = self.prefix.system.clone();
        let (late, told) = self.late_with_live_notes();
        self.late_lines = told.lines.clone();
        self.late_told = told;
        self.set_late_system(late);
        self.pin_late_tool_notes();
        self.pin_late();
        self.clear_reseat_at_compaction();
    }

    /// The fold benchmark's door onto a prompt: an exported system and tool list seated as this
    /// session's prefix, in the store (a row, and this transcript's address for it) and in memory.
    pub(crate) fn bench_seat_prefix(
        &mut self,
        system: String,
        tools_json: Vec<String>,
    ) -> Result<(), HarnessError> {
        if !self.session.items.is_empty() {
            return Err(HarnessError::Setup(
                "the bench prompt is seated before any row is appended".into(),
            ));
        }
        let prefix = StablePrefix { system, tools_json };
        // The session's ledger is the prefix's rendering, so a new prompt is a new session: the
        // rows the bench appends afterwards are tokenised against the prefix they are seated on.
        let opened = self
            .engine
            .open(&self.transcript_id, &prefix)
            .map_err(|e| HarnessError::Setup(format!("rendering the bench prompt: {e}")))?;
        let rec = StablePrefixRecord {
            dialect_sha: hex32(&self.render.spec().template_sha),
            system: prefix.system.clone(),
            tools_json: prefix.tools_json.clone(),
            tokens: opened.ledger.prefix_tokens().to_vec(),
            h_init: opened.ledger.h_init(),
            vocab_source: self.engine.vocab().source().to_string(),
            effort: self.cfg.effort.clone(),
        };
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| HarnessError::Setup("no store to record the bench prompt in".into()))?;
        let id = store
            .put_stable_prefix(&rec)
            .map_err(|e| HarnessError::Store(e.to_string()))?;
        store
            .set_transcript_prefix(&self.transcript_id, &id)
            .map_err(|e| HarnessError::Store(e.to_string()))?;
        self.session = opened;
        self.speak(prefix, id);
        // The exported prompt IS the whole system the model read: no live notes are added to it.
        self.set_late_system(String::new());
        self.pin_late();
        Ok(())
    }

    /// The fold benchmark's door onto the adapter: a fixture's fake, or a door shared with the
    /// benchmark's own arm, so the fold and the arm are answered by the same adapter.
    pub(crate) fn bench_set_door(&mut self, door: Box<dyn letibot_backend::MessagesBackend>) {
        self.provider = Some(door);
    }

    /// The door the harness holds, taken out so a caller can share it with its own requests.
    pub(crate) fn bench_take_door(&mut self) -> Option<Box<dyn letibot_backend::MessagesBackend>> {
        self.provider.take()
    }

    /// The tool schemas the prompt in force announces, as a request sends them.
    pub(crate) fn bench_tools_json(&self) -> &[String] {
        &self.prefix.tools_json
    }

    /// Whether the operator chose to wait for the next compaction to re-seat this session.
    pub fn reseat_at_compaction(&self) -> bool {
        self.reseat_at_compaction
    }

    /// Record or clear the operator's "reseat at the next compaction" choice on the session row
    /// and the registry, hiding the stale card while it stands.
    pub fn set_reseat_at_compaction(&mut self, on: bool) -> Result<(), HarnessError> {
        if self.reseat_at_compaction == on {
            return Ok(());
        }
        if let Some(store) = &self.store {
            store
                .set_reseat_at_compaction(&self.cfg.session_id, on)
                .map_err(|e| HarnessError::Store(e.to_string()))?;
        }
        self.reseat_at_compaction = on;
        if on {
            // The prompt is still stale, but the operator chose the fold: hide the card.
            self.session_registry
                .set_stale_prefix(&self.cfg.session_id, None, None);
            self.stale_told = None;
        }
        self.session_registry
            .set_reseat_at_compaction(&self.cfg.session_id, on);
        Ok(())
    }

    /// Spend the pending choice once the prompt moves (or a fold lands), without failing a fork
    /// whose store write of the flag did not land.
    fn clear_reseat_at_compaction(&mut self) {
        if !self.reseat_at_compaction {
            return;
        }
        if let Err(e) = self.set_reseat_at_compaction(false) {
            eprintln!(
                "  {}: the pending reseat-at-compaction choice was not cleared ({e})",
                self.cfg.session_id
            );
        }
    }

    /// Take on the prompt the fork just opened under, and only after the fork has landed: until then this
    /// harness still speaks the old prompt, and a `self.prefix` ahead of the transcript would make every later turn
    /// build the wrong bytes. Returns what the announced tool list gained and lost.
    pub fn adopt_reseat(
        &mut self,
        reseat: Option<(StablePrefix, String)>,
    ) -> (Vec<String>, Vec<String>) {
        let Some((prefix, id)) = reseat else {
            return (Vec::new(), Vec::new());
        };
        let before = tool_names(&self.prefix.tools_json);
        let after = tool_names(&prefix.tools_json);
        self.speak(prefix, id);
        (
            after.difference(&before).cloned().collect(),
            before.difference(&after).cloned().collect(),
        )
    }

    /// The fork: replace the resident history with one summary item, in a new transcript the store links back to
    /// this one. Split from `compact` so it runs without a model server, and the old transcript is persisted first
    /// and kept whole, since compaction never deletes anything, it stops carrying the history.
    pub fn fork_to_summary(
        &mut self,
        outcome: &CompactionOutcome,
        onto: Option<&StablePrefix>,
        onto_id: Option<&str>,
        tail: ForkTail<'_>,
    ) -> Result<ForkReport, HarnessError> {
        self.fork_onto(outcome, onto, onto_id, tail, Vec::new())
    }

    /// The fork, with the items the new transcript opens with handed in, or none for the note a compaction writes
    /// about itself. A rolling swap hands in its frozen segments and the facts item. One body for every fork, because everything around the first item is the same act: the old transcript
    /// kept, the store row linking them, the fingerprint, the swap. `/clear` is the one caller with its own item.
    pub(crate) fn fork_onto(
        &mut self,
        outcome: &CompactionOutcome,
        onto: Option<&StablePrefix>,
        onto_id: Option<&str>,
        tail: ForkTail<'_>,
        lead: Vec<TranscriptItem>,
    ) -> Result<ForkReport, HarnessError> {
        let tail_items: &[TranscriptItem] = tail.items;
        // A summary that came back empty stands in for nothing: forking on it would drop every row
        // before the tail and say nothing was summarised.
        if lead.is_empty()
            && let Some(dropped) = letibot_turn::dropped_for_nothing(
                &outcome.summary,
                tail_items.len(),
                self.session.items.len(),
            )
        {
            self.recall_map.clear();
            let why = format!(
                "the summary turn answered with no text ({} token(s) generated, {} tool call(s)), \
                 so the {dropped} older row(s) it was to \
                 stand in for would have been dropped. The compaction is refused and the \
                 conversation is whole; `/compact` tries again.",
                outcome.generated_tokens, outcome.tool_calls
            );
            self.hub.warn("compaction_empty_summary", why.clone());
            return Err(HarnessError::Setup(why));
        }
        let tail_split = tail.split;
        let old_id = self.transcript_id.clone();
        let was_tokens = self.sent_len() as usize;
        // Whether this fork carries the conversation verbatim - a re-ingest (`/reseat`):
        // no summary, no first item of its own, every row of the history in the tail. Then the
        // provider's last measurement still describes the conversation, and is kept (below).
        let verbatim = lead.is_empty()
            && outcome.summary.is_empty()
            && tail_split.is_none()
            && tail_items.len() == self.session.items.len();
        let prefix_before = self.session.prompt_prefix_len() as i64;
        // The prefix the FORK opens under, which is the caller's choice and not always this session's: a
        // compaction keeps the one the conversation speaks under, and a re-seat exists to hand in a different one.
        // Cloned rather than borrowed, since `persist` needs `&mut self`.
        let onto: StablePrefix = onto.cloned().unwrap_or_else(|| self.prefix.clone());
        let onto_id: String = onto_id
            .map(str::to_string)
            .unwrap_or_else(|| self.prefix_id.clone());
        // The old transcript is flushed with the summary turn in it, before the fork writes anything: a fork that
        // dropped the turn that justified it would leave the store unable to say where the summary came from. With
        // no store this is a no-op.
        self.persist()?;
        let Some(store) = self.store.as_ref() else {
            return Err(HarnessError::Setup(
                "compaction needs a store to fork into; this session has none, so there \
                 is nowhere to put the replacement history and nothing to link it to"
                    .into(),
            ));
        };
        let n: i64 = store
            .connection_of("transcript")
            .query_row(
                "SELECT COUNT(*) FROM transcript WHERE session_id = ?1",
                [self.cfg.session_id.as_str()],
                |r| r.get(0),
            )
            .map_err(|e| HarnessError::Store(e.to_string()))?;
        let new_id = format!("{}#t{}", self.cfg.session_id, n);
        // The fork point is the session log's seq, which is what
        // `forked_at_seq` means: where in the session's event stream the divergence
        // happened, not where in the transcript.
        let forked_at = self.hub.head_seq();
        // Nothing is written to the store yet, since a row that went in before a row of the new transcript
        // existed would let a crash during the carry resume onto a partial conversation. The row goes in UNSEALED before
        // the swap, and the seal, the fingerprint and the stale flag follow the last row.
        let fingerprint = prefix_fingerprint(self.cfg.seat, &onto);
        let mut next = self
            .engine
            .open(&new_id, &onto)
            .map_err(|e| HarnessError::Setup(format!("opening the compacted transcript: {e}")))?;
        // A record that was cut off says so, in the record: this base is what every later turn reads as the whole
        // of what came before, so it must not claim to be the summary of the full history with a third of it missing.
        // Not a refusal, since a session at the wall has nowhere else to go, and the sentence goes FIRST.
        let cut = if outcome.truncated {
            " The summary is incomplete (cut off); treat anything missing as unknown and check \
             with `transcript`."
        } else {
            ""
        };
        // A fork that summarised says so; an empty summary is `reingest` and must not claim a replacement the model cannot see. `CompactionTail::why_line` words the tail case.
        // Every reason reaches the row: the recent past being absent is a fact a reader of this base needs, whatever caused it.
        let tail_why_text = match tail.because {
            "" => None,
            because => Some(
                letibot_sessionlog::event::CompactionTail {
                    turns: Vec::new(),
                    carried: tail_items.len() as u64,
                    because: because.to_string(),
                    dropped: 0,
                }
                .why_line()
                .unwrap_or_default(),
            ),
        };
        let carried = match tail_items.len() {
            // WHY there is no tail, said in the row itself, because an absence with two causes and one appearance
            // cannot be told apart otherwise. Here and not only on the wire, since this is the durable one: the store
            // has no events table, so after a restart the item is all a reader has.
            0 if !tail.because.is_empty() => format!(" {}", tail_why_text.unwrap_or_default()),
            0 => String::new(),
            _ => " The most recent messages follow verbatim.".to_string(),
        };
        let mid_exchange = match tail_split {
            None => String::new(),
            Some(TailSplit { .. }) => " The verbatim part starts mid-exchange; its first \
                 message answers something not shown."
                .to_string(),
        };
        // What the record was not shown sits UNDER it, in the base and not in a tool's reply: a
        // reader that has the record and not the map has been told what was lost and not where it
        // is. Taken rather than read, so a fork that does not use it does not leak it into the next.
        let evicted = std::mem::take(&mut self.recall_map);
        let map = letibot_turn::evict::map_text(&evicted);
        let map = if map.is_empty() {
            String::new()
        } else {
            format!("\n\n{map}")
        };
        // Exact identifiers under the record and above the map: the model copies them by hand
        // and can get one wrong; the harness reads them off the tool results.
        let facts = match (lead.is_empty(), outcome.summary.is_empty()) {
            (true, false) => match self.harness_facts() {
                f if f.is_empty() => String::new(),
                f => format!("\n\n{f}"),
            },
            _ => String::new(),
        };
        // Said before the match below takes `lead`: a prune is the one fork that carries every
        // row AND opens with its own item, which is what picks its progress labels further down.
        let pruned = !lead.is_empty() && tail_items.len() == self.session.items.len();
        let leads: Vec<TranscriptItem> = match lead.is_empty() {
            false => lead,
            true => vec![TranscriptItem::System {
                text: if outcome.summary.is_empty() {
                    // One line, no transcript id: the `[reseat]` notice is the one that says what
                    // changed, and a carried conversation keeps every earlier re-seat's note, so
                    // these stacked two and three deep.
                    "System prompt and tools updated; the conversation continues unchanged. \
                     Nothing was summarised."
                        .to_string()
                } else {
                    format!(
                        "Earlier conversation is replaced by this summary (full history: \
                     `transcript` tool).{carried}{mid_exchange}{cut}\n\n{}{facts}{map}",
                        outcome.summary
                    )
                },
                origin: SystemOrigin::Update,
            }],
        };
        // The recent past is carried verbatim, not described: compaction that kept none of it would leave a session
        // unable to see the turn it was in the middle of. The newest items under their own budget, appended
        // after the summary, mapped to the wire's role and text as appended so the report and the bytes cannot differ.
        let led = leads.len();
        let mut body: Vec<TranscriptItem> = Vec::with_capacity(led + tail_items.len());
        body.extend(leads);
        body.extend_from_slice(tail_items);
        // The tail is a WRITE into the new transcript, so every tool result in it is bounded
        // by the cap its tool renders under before a row is rendered or stored.
        let body = self.bounded_items(&body).unwrap_or(body);
        let tail_turns = wire_turns(&body[led..]);

        // A carry the head can watch: rendering and writing the new transcript is the long half of a fork, and the
        // worker is inside this command until it ends. Said from the first moment, then once per committed chunk and
        // never per row, and ended by the final total, which clears the line.
        let carrying = body.len() >= FILLING_STRIDE;
        // Two phases, each with its own bar: the render onto the new prompt, which is the long one,
        // and the write of the rendered rows to the store.
        let (rendering_what, filling_what) = if verbatim {
            (
                "re-seating: rendering the conversation onto the new prompt",
                "re-seating: writing the carried conversation",
            )
        } else if pruned {
            // A prune: every row carried with the oldest bodies stubbed. Not "compacting", which
            // would read as a summary turn that never ran.
            (
                "pruning: rendering the pruned conversation",
                "pruning: writing the pruned conversation",
            )
        } else {
            (
                "compacting: rendering the new transcript",
                "compacting: writing the new transcript",
            )
        };
        if carrying {
            self.filling(rendering_what, "rows", 0, body.len() as u64);
        }
        let mut sink = CapturingSink::new(self.hub.clone());
        let hub = self.hub.clone();
        let rendered =
            next.append_items_reporting(&self.engine, &body, &mut sink, &mut |done, of| {
                // Every `FILLING_STRIDE` rows and the last, as every other fill ticks.
                if carrying && (done % FILLING_STRIDE as u64 == 0 || done == of) {
                    hub.publish(letibot_sessionlog::SessionEvent::Filling {
                        what: rendering_what.to_string(),
                        unit: "rows".to_string(),
                        done,
                        total: of,
                    });
                }
            });
        if carrying {
            // The write's own bar starts from nothing, so a reader sees the second phase begin.
            self.filling(filling_what, "rows", 0, body.len() as u64);
        }
        if let Err(e) = rendered {
            if carrying {
                self.filling(filling_what, "rows", body.len() as u64, body.len() as u64);
            }
            return Err(e.into());
        }
        // The transcript row, unsealed (see above), with a busy store's patience.
        let registered = {
            let (session_id, new_id, onto_id, old_id) =
                (&self.cfg.session_id, &new_id, &onto_id, &old_id);
            self.store_patiently("the fork's transcript row", |store| {
                store.put_fork_unsealed(new_id, session_id, onto_id, old_id, forked_at as u32)
            })
        };
        if let Err(e) = registered {
            if carrying {
                self.filling(filling_what, "rows", body.len() as u64, body.len() as u64);
            }
            return Err(e);
        }
        // The swap is the point of no return, after every store write that could fail: a harness that swapped and
        // then could not persist would be a session whose transcript row exists and whose body does not.
        // The fold's own request spoke the late tier the live conversation had; the base it
        // lands on reads the notes as they are now.
        self.refresh_late_from_disk();
        let mut next = next;
        if !self.late_system.trim().is_empty() {
            next.set_late(
                &self.engine,
                vec![TranscriptItem::System {
                    text: self.late_system.clone(),
                    origin: SystemOrigin::Update,
                }],
            )
            .map_err(|e| HarnessError::Setup(format!("rendering the late prompt: {e}")))?;
        }
        self.session = next;
        self.transcript_id = new_id.clone();
        self.persisted = 0;
        self.pin_late();
        // A fold, a rolling swap or `/compact` replaced the prefix the server holds: the next turn
        // goes full, counted as expected.
        letibot_provider::delta_turns::forget_after_fold(&crate::harness::open::delta_chain_path(
            &self.cfg,
        ));
        self.unsealed_fork = Some(UnsealedFork {
            transcript_id: new_id.clone(),
            fingerprint,
        });
        // A settlement nobody was told is owed in THIS conversation, not the one just left:
        // re-armed here, after the swap, so the wake that says it writes into the new transcript.
        if self.rearm_owed_settlements() > 0 {
            // Nothing else rings for a row that has already settled, so the fork rings: the turn
            // that says it comes after this one, whichever door opens it.
            self.session_registry.bell().ring_wake(&self.cfg.session_id);
        }
        self.reconcile(&mut sink, &body);
        // The stored context size describes the old conversation, which this fork replaced.
        // A verbatim fork keeps its count and moves its ledger anchor; any other fork has nothing measured on its new base. The ratio is not about the old conversation, so it rides the fork.
        let prefix_delta = self.session.prompt_prefix_len() as i64 - prefix_before;
        let kept = self.store.as_ref().and_then(|store| {
            if verbatim {
                store
                    .session(&self.cfg.session_id)
                    .ok()
                    .flatten()
                    .and_then(|row| {
                        let ledger = (row.context_ledger? as i64 + prefix_delta).max(1) as u64;
                        Some((row.context_tokens?, row.context_cached, ledger))
                    })
            } else {
                self.carried_pair()
                    .map(|(tokens, ledger)| (tokens, None, ledger))
            }
        });
        // In the header's unit. Only a verbatim carry onto the same prompt is still the provider's count.
        let context_after = match kept {
            Some((tokens, _, _)) => letibot_sessionlog::event::ContextAfter {
                tokens,
                estimated: !verbatim || prefix_delta != 0,
            },
            None => letibot_sessionlog::event::ContextAfter {
                tokens: self.wall_count(self.sent_len()),
                estimated: self.provider.is_some() || self.engine.vocab().is_bytes(),
            },
        };
        // AND EVERY ROW JUST PUBLISHED REPLACED THE ONES EVERY READER HOLDS: `append_items` publishes under
        // `new_id`, so a reader folding what it is told draws both conversations. The event names the transcript it
        // replaces, not a count, and goes AFTER the rows, so a fork that failed has not already emptied every reader.
        self.hub
            .publish(letibot_sessionlog::SessionEvent::TranscriptForked {
                transcript_id: new_id.clone(),
                parent_id: old_id.clone(),
                context_after: Some(context_after),
            });
        // The write, ticking per committed chunk - see "a carry the head can watch" above.
        let what = filling_what;
        let hub = self.hub.clone();
        let total = body.len() as u64;
        let persisted = self.persist_reporting(&mut |done, of| {
            if carrying {
                hub.publish(letibot_sessionlog::SessionEvent::Filling {
                    what: what.to_string(),
                    unit: "rows".to_string(),
                    done,
                    total: of,
                });
            }
        });
        if carrying && persisted.is_err() {
            // The line must not be left walking over a write that stopped.
            self.filling(what, "rows", total, total);
        }
        // Past the swap a failed write is not a failed fork: the session speaks the new transcript in this daemon,
        // so returning an error sent every caller down its refusal path - `reingest` returned before the prefix moved,
        // and the operator was told nothing changed. The rows stay in memory and the next store write takes them up.
        if let Err(e) = persisted {
            self.hub.warn(
                "fork_unstored",
                format!(
                    "the conversation moved to {new_id} in this daemon, but its rows are not all \
                     stored yet ({e}). They are written with the next store write; until then a \
                     restart resumes {old_id}, as it was before the fork."
                ),
            );
        }
        if let Some(store) = &self.store {
            let _ = match kept {
                Some((tokens, cached, ledger)) => {
                    store.set_context(&self.cfg.session_id, Some(tokens), cached, Some(ledger))
                }
                None => store.set_context(&self.cfg.session_id, None, None, None),
            };
        }
        Ok(ForkReport {
            transcript_id: new_id,
            parent_id: old_id,
            forked_at,
            was_tokens,
            base_tokens: self.session.prompt_len(),
            truncated: outcome.truncated,
            tail_items: tail_items.len(),
            // The reason, in the wire's own shape - and `None` when there is no reason to
            // give, which is a re-seat and a re-ingest (`ForkTail::NONE` passes `""`).
            tail_why: (!tail.because.is_empty()).then(|| {
                letibot_sessionlog::event::CompactionTail {
                    turns: tail_turns.clone(),
                    carried: tail_items.len() as u64,
                    because: tail.because.to_string(),
                    dropped: tail_split.map(|s| s.dropped as u64).unwrap_or(0),
                }
            }),
            tail_dropped: tail_split.map(|s| s.dropped),
            tail_turns,
            tail_because: tail.because.to_string(),
            // Set by the fold that judged it - `compact_inner`, where the record's real size is
            // known; a prune, a re-seat and a re-ingest inherit the request whole and judge nothing.
            judged: None,
        })
    }

    /// The stored pair a fork carries across itself: the new base sized as it will be sent, and that same base
    /// through the last measured ratio. `None` when nothing measured one - a local session, where the ledger IS the
    /// count, or a metered one whose first round has not happened - so nothing is claimed there.
    fn carried_pair(&self) -> Option<(u64, u64)> {
        let (ledger_at, provider) = self.wall_anchor.as_ref()?.scale?;
        if ledger_at == 0 || provider == 0 {
            return None;
        }
        let ledger = &self.session.ledger;
        let late = self.session.late_tokens().len() as u64;
        let prefix = u64::from(ledger.prefix_len()) + late;
        let base = prefix
            + sent_since(
                ledger,
                &self.session.items,
                &self.sent_sizes(),
                prefix,
                late,
                self.provider.is_some(),
                self.echoes_reasoning(),
            );
        let tokens = ((base as u128 * provider as u128) / ledger_at as u128) as u64;
        (base > 0 && tokens > 0).then_some((tokens, base))
    }

    /// Every row of the fork is stored, so make it the session's conversation: the seal, then the fingerprint and
    /// the stale flag that follow the transcript. A seal that fails stays owed and is retried after the next store
    /// write; the parent is still what a resume opens, which is consistent, only behind.
    pub(crate) fn seal_fork(&mut self) {
        let Some(u) = self.unsealed_fork.take() else {
            return;
        };
        if u.transcript_id != self.transcript_id {
            // Superseded by a later fork before its rows were all written: a dead branch.
            return;
        }
        let Some(store) = &self.store else {
            return;
        };
        if let Err(e) = store.seal_transcript(&u.transcript_id) {
            eprintln!("  store: sealing {}: {e}", u.transcript_id);
            self.unsealed_fork = Some(u);
            return;
        }
        if let Err(e) = store.set_prefix_fingerprint(&self.cfg.session_id, &u.fingerprint) {
            eprintln!("  store: the fork's prefix fingerprint: {e}");
        }
        self.session_registry
            .set_stale_prefix(&self.cfg.session_id, None, None);
        // And the model may be told about a LATER staleness, once, as it was about this one.
        self.stale_told = None;
    }

    /// A resume restores the wall controller's `Stuck` from the row it wrote: without this the row is only read on
    /// the lazy path a head's switch reaches, and the one resume everybody types would come back re-armed. And it is
    /// no longer for good, since the first round that measures comfortably below the wall releases it.
    pub fn restore_auto_compact(&mut self) -> Option<String> {
        let (before, measured) = self
            .store
            .as_ref()
            .and_then(|s| s.session(&self.cfg.session_id).ok())
            .flatten()?
            .auto_compact_stood_down?;
        // Idempotent: a second caller (a head switching IN to a live session)
        // finds the controller already stuck and says nothing.
        if self.cfg.wall.is_stuck() {
            return None;
        }
        // A pair that cannot be the provider's count is not a finding: a provider counts nothing past its own
        // window, so a stored measured value over the window is the old guard's pair in LEDGER tokens. Such a row is
        // cleared and not restored, and the next measured round decides, which is the controller's rule anyway.
        if let Some(window) = self.cfg.context_window
            && measured > window
        {
            if let Some(store) = &self.store {
                let _ = store.set_auto_compact_stood_down(&self.cfg.session_id, None);
            }
            return None;
        }
        self.cfg.wall.restore_stuck(before, measured);
        self.publish_settings();
        Some(format!(
            "restored with compaction before a turn OFF: the wall controller was stuck \
             (a fold of {before} measured {measured}, still at the wall). A turn the \
             provider refuses is still folded, and a measured count comfortably below the \
             wall re-arms it"
        ))
    }
}

/// The stored provider count and the ledger length it was measured at, as an anchor `(ledger,
/// provider)` that [`roll_resident`] adds later appends to. Nothing is divided, so a stale count
/// cannot shrink a big ledger and a later append cannot throw the count away.
///
/// `None` (the unscaled window) for no stored pair, a stored ledger longer than the rebuilt one
/// (another conversation), or a zero on either side. A free function so it is testable offline.
pub(crate) fn recovered_scale(
    stored_provider: Option<u64>,
    stored_ledger: Option<u64>,
    ledger_now: usize,
) -> Option<(u64, u64)> {
    let provider_tokens = stored_provider?;
    let stored_ledger = stored_ledger?;
    if provider_tokens == 0 || stored_ledger == 0 || ledger_now == 0 {
        return None;
    }
    if stored_ledger > ledger_now as u64 {
        return None;
    }
    Some((stored_ledger, provider_tokens))
}

/// Whether the round about to be sent stops at the wall: `resident` is the ledger count of the prompt it would
/// send, `reserve` what that round may ADD before the next check - `Config::round_reserve`, which is the door's own
/// generation room plus the tool results already in hand - and `window` the planning window, in the same units.
/// Round 0 stops only past the window itself and only where a compaction could make room, since a prompt whose
/// message zero alone is past it is a session no summary rescues.
pub(crate) fn wall_stops_round(
    round: usize,
    resident: u64,
    prefix: u64,
    reserve: u64,
    window: u64,
) -> bool {
    if round == 0 {
        resident > window && prefix + reserve < window
    } else {
        super::models::over_the_window(resident, reserve, window)
    }
}

/// Whether the wall stops this round: [`wall_stops_round`]'s arithmetic plus where the count came
/// from. A ledger count nothing measured is bytes, not tokens, so at round 0 it does not stop the
/// turn and the provider's refusal (`WallWhy::Refused`) decides. A carried ratio is a measurement.
pub(crate) fn wall_stops_this_round(
    round: usize,
    resident: u64,
    prefix: u64,
    reserve: u64,
    window: u64,
    basis: crate::config::WallBasis<'_>,
) -> bool {
    if round == 0 && basis == crate::config::WallBasis::Unmeasured {
        return false;
    }
    wall_stops_round(round, resident, prefix, reserve, window)
}

/// Where the smaller-tail fold splits: the ordinary fold's split moved later until the verbatim part is at most
/// half what it was, or the ordinary split unchanged when the longer first part would not fit one summary call, where
/// the next rung is the answer.
pub(crate) fn smaller_tail(
    per_item: &[u64],
    prefix_tokens: u64,
    window: u64,
    split: usize,
) -> usize {
    let verbatim: u64 = per_item[split..].iter().sum();
    let mut rest = verbatim;
    let mut at = split;
    while at + 1 < per_item.len() && rest > verbatim / 2 {
        rest -= per_item[at];
        at += 1;
    }
    let first: u64 = per_item[..at].iter().sum();
    if prefix_tokens + first + letibot_turn::WRITE_ROOM <= window {
        at
    } else {
        split
    }
}

/// What a summary turn's record is expected to cost, for [`fold_leaves_room`]'s arithmetic: the
/// ratio's share of the room a conversation leaves, under the cap every record is held to. Errs
/// high on purpose - a record guessed small promises room the fold then does not free.
pub(crate) fn record_estimate(window: u64, prefix_tokens: u64, headroom: u64) -> u64 {
    let room = window
        .saturating_sub(prefix_tokens)
        .saturating_sub(headroom);
    let share = (room as u128 * letibot_turn::SUMMARY_FIDELITY_PER_MILLE as u128 / 1_000) as u64;
    share.clamp(
        letibot_turn::MIN_SUMMARY_TOKENS,
        letibot_turn::MAX_SUMMARY_TOKENS,
    )
}

/// Whether a fold that keeps `tail` tokens verbatim leaves the next turn its room: the prompt, the
/// record its summary writes and the tail, against the wall (`window - headroom`). A fold whose own
/// tail sits at the wall frees nothing, and its summary turn is spent proving it.
pub(crate) fn fold_leaves_room(prefix_tokens: u64, tail: u64, window: u64, headroom: u64) -> bool {
    prefix_tokens + tail + record_estimate(window, prefix_tokens, headroom) + headroom < window
}

/// What a fold's new base costs to read again, said once per fold: the record and the verbatim tail
/// past the system prefix, which a prefix cache cannot reuse, at the prefill rate the session's own
/// rounds measured - `measured` as the server counts them. `None` says the ledger's count alone.
pub(crate) fn reread_said(cold_tokens: u64, measured: Option<(u64, f64)>) -> String {
    if cold_tokens == 0 {
        return String::new();
    }
    // A rate nobody measured positive is no rate: a count over it is not a time.
    match measured.filter(|(_, rate)| *rate > 0.0) {
        Some((tokens, rate)) => {
            let secs = tokens as f64 / rate;
            format!(
                " A fold re-reads ~{tokens} tokens, ~{secs:.0}s at this door's measured {rate:.0} tok/s prefill."
            )
        }
        None => format!(
            " A fold re-reads ~{cold_tokens} tokens of record and tail, cold: no round here has \
             measured a prefill rate yet."
        ),
    }
}

/// The split a fold runs, and what the fold the size called for would have left - so the line that
/// announces the fold can say why it is not the one the size asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FoldSplit {
    /// Where the fold summarises up to: `items.len()` carries nothing verbatim at all.
    pub(crate) split: usize,
    /// The verbatim tail the size's own fold would have left, when that alone was over what the
    /// next turn needs. `None` when the size's own fold is the one running.
    pub(crate) passed_over: Option<u64>,
}

impl FoldSplit {
    /// The sentence a `compacting` warning carries: what the fold summarises, what it keeps, and -
    /// when the size's fold was passed over - the tail that would still have been at the wall.
    /// `items` is the history's length, so a `split` at the end reads as nothing carried at all.
    pub(crate) fn said(&self, items: usize) -> String {
        let keeps = if self.split >= items {
            "nothing is carried verbatim: one record replaces the whole history"
        } else {
            "continuing on the summary plus the rest, verbatim"
        };
        let why = match self.passed_over {
            Some(tail) => format!(
                ". The fold the size called for would have kept {tail} token(s) verbatim, still at \
                 the wall and freeing nothing the next turn can use, so it was not run - and no \
                 summary turn was spent on it"
            ),
            None => String::new(),
        };
        format!("summarising the first {} item(s), {keeps}{why}", self.split)
    }
}

/// The fold that can, decided BEFORE any summary turn is spent on one that cannot: `split` itself
/// when its verbatim tail leaves the next turn its room, the smaller-tail rung when halving that
/// tail does, and the whole history in one record when only that does. `None` when no single-record
/// fold can make room, and the fold that can is then the caller's two-half plan.
///
/// Measured (lead 61): a fold of 984574 tokens kept 3874 items verbatim and left 983066 of
/// 1048576 - 1.5k freed against the 65536 the next turn needed, for a full summary turn.
pub(crate) fn fold_split_with_room(
    split: usize,
    per_item: &[u64],
    prefix_tokens: u64,
    window: u64,
    headroom: u64,
) -> Option<FoldSplit> {
    let tail_at = |at: usize| per_item[at.min(per_item.len())..].iter().sum::<u64>();
    let passed_over = tail_at(split);
    if fold_leaves_room(prefix_tokens, passed_over, window, headroom) {
        return Some(FoldSplit {
            split,
            passed_over: None,
        });
    }
    let smaller = smaller_tail(per_item, prefix_tokens, window, split);
    let carried = if smaller != split {
        tail_at(smaller)
    } else {
        passed_over
    };
    if smaller != split && fold_leaves_room(prefix_tokens, carried, window, headroom) {
        return Some(FoldSplit {
            split: smaller,
            passed_over: Some(passed_over),
        });
    }
    // Nothing verbatim, and one record for the whole history - only when that history fits a
    // single summary call, which is what makes it one turn rather than the two-half plan.
    let whole: u64 = per_item.iter().sum();
    (split < per_item.len() && prefix_tokens + whole + letibot_turn::WRITE_ROOM <= window)
        .then_some(FoldSplit {
            split: per_item.len(),
            passed_over: Some(passed_over),
        })
}

/// What the fold's loop has learned from the door: that it refused the fold for length, and the
/// window it named when it named one. Both go into the give-up sentence, because the attempt that
/// stops asking is not always one the door refused - a halved budget can simply leave a plan with
/// nowhere to fit.
#[derive(Default)]
struct DoorSay {
    refused: bool,
    window: Option<u64>,
}

/// How much of a door's own window a fold leaves unspoken for, in per-mille. The number is a
/// measured error: a child switched from a 1M-token model to a 262144 one had its fold prompt
/// counted 1.2% OVER the new door's `n_ctx`, because the ratio converting the resident count was
/// the model the session left. 25 per mille clears that, and is small enough to leave every plan
/// that fits the door's own number where the fixtures sized by that number still find it.
pub(crate) const FOLD_MARGIN_PER_MILLE: u64 = 25;

/// How many times one compaction may ask the door at all. Every ask after a refusal is smaller than
/// the one it answers, so this bounds the waste rather than the correctness: four asks is enough to
/// come at a window from any estimate this side of nonsense, and a door still refusing after that
/// is not going to read the fold.
pub(crate) const MAX_FOLD_ATTEMPTS: u32 = 4;

/// What a fold's request asks to WRITE as well as read, in the door's tokens: the cap the request
/// names, which a messages door counts against its window. The daemon's own completion door is sent
/// no cap (`crates/turn/src/completion.rs` has no `n_predict`) and refuses on the prompt alone, so
/// for it the reserve is nothing. Of the fold's two caps this is the record's, the larger.
pub(crate) fn fold_output_cap(cfg: &Config) -> u64 {
    match cfg.provider {
        Some(_) => u64::from(letibot_turn::summary_output_tokens(None)),
        None => 0,
    }
}

/// The window the FIRST fold attempt plans against, in ledger units. `planning_window` is the right
/// answer when the ratio in it was measured on the door answering; when it is carried from another
/// model - the standing state after a switch to a smaller one - the same text is a different size
/// to the door that has to read it, so the plan keeps the margin that error is measured at.
pub(crate) fn fold_budget(cfg: &Config) -> u64 {
    let window = cfg.planning_window().unwrap_or(u64::MAX);
    if cfg.carried_note().is_none() {
        return window;
    }
    window - (u128::from(window) * u128::from(FOLD_MARGIN_PER_MILLE) / 1000) as u64
}

/// The window to plan the NEXT fold against, from the door's own two numbers, all in the fold's
/// ledger units (the caller converts the refusal first). Its window less the request's write cap
/// and the margin is the room; the budget maps to it by the share of what the door refused.
/// `Some` only for a window STRICTLY smaller than the one given, and `None` when no room is left.
pub(crate) fn fold_window_after_refusal(
    window: u64,
    refusal: super::turns::ContextLengthRefusal,
    cap: u64,
) -> Option<u64> {
    let (Some(counted), Some(limit)) = (refusal.requested, refusal.limit) else {
        // A refusal naming neither number is still a refusal for length: halve the budget rather
        // than re-send the prompt that was just refused.
        return (window > 1).then_some(window / 2);
    };
    if counted == 0 || limit == 0 {
        return None;
    }
    let room = limit
        .checked_sub(cap)?
        .checked_sub(limit / FOLD_MARGIN_PER_MILLE)?;
    if room == 0 {
        return None;
    }
    // A plan that overran the budget is cut in proportion to what the door counted; one that fit
    // under the budget is cut to the door's own room. Both are the same unit now.
    let next = ((window.min(counted) as u128) * u128::from(room) / u128::from(counted)) as u64;
    (next > 0 && next < window).then_some(next)
}

/// What a piece of text costs, in the ledger's own count: this session's vocabulary, with the
/// four-bytes-a-token rule only as the fallback a tokeniser that refused leaves. One spelling,
/// because a judgement made in one count and a row printed in another is how a fold lies.
pub(crate) fn counted(vocab: &letibot_tokencore::Vocab, text: &str) -> u64 {
    match vocab.tokenize_text(text) {
        Ok(ids) => ids.len() as u64,
        Err(_) => (text.chars().count() as u64).div_ceil(letibot_turn::CHARS_PER_TOKEN),
    }
}

/// The passes a fold of this history runs, from the window and the items and nothing else.
/// `None` is a prompt that leaves no room for a slice at all, which no plan can mend: the words are
/// the same ones the `Hopeless` arm gives, because the reader's next move is the same.
fn rolling_plan(
    items: &[TranscriptItem],
    per_item: &[u64],
    prefix_tokens: u64,
    window: u64,
    shown: impl Fn(u64) -> u64,
) -> Result<letibot_turn::RollingPlan, HarnessError> {
    letibot_turn::plan_rolling(items, per_item, prefix_tokens, window).ok_or_else(|| {
        HarnessError::Setup(format!(
            "this session's PROMPT is {} token(s) of a {} token window, and \
             what is left of it cannot hold a record and the slice a fold would read. Nothing was \
             compacted. What helps is a larger --context-window if the server has one, a shorter \
             --system, or fewer seated tools.",
            shown(prefix_tokens),
            shown(window)
        ))
    })
}

/// What the map under a record costs, in the ledger's count: one line per unit whose body the base
/// does not hold, at the vocabulary that will send it. Zero when nothing was evicted, because a map
/// with no lines under its heading reads as a loss the base does not state.
pub(crate) fn map_tokens(
    vocab: &letibot_tokencore::Vocab,
    units: &[letibot_turn::evict::Unit],
) -> u64 {
    let map = letibot_turn::evict::map_text(units);
    if map.is_empty() {
        0
    } else {
        // The blank line the fork puts between the record and the map.
        counted(vocab, &map).saturating_add(2)
    }
}

/// What the facts section under a record costs, in the ledger's count, with the blank line before
/// it. Zero when there is no section.
pub(crate) fn facts_tokens(vocab: &letibot_tokencore::Vocab, facts: &str) -> u64 {
    if facts.is_empty() {
        0
    } else {
        counted(vocab, facts).saturating_add(2)
    }
}

/// What a pin costs, in ledger tokens: the same ratio the rest of this module estimates with, since a
/// pin is text competing with the record for one window and never a measured count.
fn pin_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(letibot_turn::CHARS_PER_TOKEN)
}

/// The sentence for a fold whose own estimate said it fitted and whose measurement said otherwise:
/// what the estimate was, what the provider counted, and the items the base spends its room on.
/// A warning of its own because the rung above presses harder automatically - what nobody can see
/// without this is that the arithmetic promised room the request did not have, and where the room
/// went. The named items are the base's largest, which is the half of the answer a count cannot give.
pub(crate) fn estimate_missed(
    fold: crate::wall::Fold,
    estimate: u64,
    measured: u64,
    window: u64,
    headroom: u64,
    kept: &[crate::wall::Kept],
) -> String {
    let over = measured.saturating_sub(estimate);
    let target = window.saturating_sub(headroom);
    let mut said = format!(
        "the {} fold's base was estimated at {estimate} of {window} and the provider counted \
         {measured}: {over} more than the estimate, and over the {target} the next round needs. \
         The estimate said this fold made room and it did not.",
        fold.name()
    );
    if kept.is_empty() {
        said.push_str(
            " Nothing in the base is large enough to name: the record and the prefix are the \
             whole of it.",
        );
    } else {
        let named: Vec<String> = kept
            .iter()
            .map(|k| format!("{} ({} tokens)", k.what, k.tokens))
            .collect();
        said.push_str(&format!(
            " The base's largest items are {}.",
            named.join(", ")
        ));
    }
    said.push_str(
        " The next compaction is the harder fold, so nothing needs doing unless it repeats: then a \
         smaller tail share, or a larger window, is what changes the arithmetic.",
    );
    said
}

/// The closing line of an automatic compaction, in one unit, said once, shared by both doors so they cannot word
/// the same fact two ways. The after-count of a metered session is an estimate until a round on the new base measures
/// it, so the line prints `≈ N` rather than an estimate beside a measurement as if they were the same kind of number.
pub(crate) fn compacted_line(before: u64, after: Resident, unit: &str, metered: bool) -> String {
    if metered && after.measured.is_none() {
        return format!(
            "compacted: {before} → ≈ {} {unit} resident, estimated until the next round \
             measures it (the new base sized as it will be sent).",
            after.tokens
        );
    }
    format!("compacted: {before} → {} {unit} resident.", after.tokens)
}

/// The line a compaction leaves in the daemon's log: the sentence the head is given, plus the cut
/// remark the sentence has no room for, so one compaction is not two accounts.
pub(crate) fn compaction_logged(sentence: &str, cut: &str) -> String {
    format!("{sentence}{cut}")
}

/// What stopped a fold that did not land, as one word for the compaction event's `why`: the daemon's
/// own refusals by the sentence they refuse with, the summary turn's by its ending, the door's by
/// whether it refused for length - so a run of failures is counted by cause and not read from the code.
pub(crate) fn compaction_failed_because(e: &HarnessError) -> &'static str {
    use letibot_turn::TurnFailure;
    match e {
        HarnessError::Turn(TurnFailure::SummaryCutOff { .. }) => "summary_cut_off",
        HarnessError::Turn(TurnFailure::SalvageExhausted { .. }) => "salvage_exhausted",
        HarnessError::Turn(TurnFailure::EmptyLength { .. })
        | HarnessError::Turn(TurnFailure::UnfinishedReasoning { .. }) => "empty_answer",
        HarnessError::Turn(TurnFailure::Cancelled) => "cancelled",
        HarnessError::Turn(TurnFailure::Guard { .. }) => "guard",
        HarnessError::Turn(TurnFailure::BatchTruncated { .. }) => "batch_truncated",
        HarnessError::Store(_) => "store",
        HarnessError::Endpoint { .. } | HarnessError::Turn(TurnFailure::Http(_))
            if super::turns::context_refusal_of(e).is_some() =>
        {
            "door_refused_length"
        }
        HarnessError::Endpoint { .. } | HarnessError::Turn(TurnFailure::Http(_)) => "endpoint",
        HarnessError::Turn(_) => "turn",
        HarnessError::Setup(said) => {
            if said.contains("proposed") && said.contains("tool call") {
                "summary_refused"
            } else if said.contains("answered with no text") {
                "empty_summary"
            } else if said.contains("refused pass") {
                "door_refused_length"
            } else if said.contains("leaves nothing for a slice")
                || said.contains("cannot get the session under the wall")
                || said.contains("no plan this side of it fits")
                || said.contains("PROMPT is")
            {
                "no_room"
            } else if said.contains("no context window is known") {
                "no_window"
            } else {
                "setup"
            }
        }
        HarnessError::LoopBound { .. }
        | HarnessError::ContextWall { .. }
        | HarnessError::NoProgress { .. }
        | HarnessError::LimitParked { .. }
        | HarnessError::SeatWait { .. }
        | HarnessError::DaemonRestart { .. } => "other",
    }
}

/// Where the provider last counted this conversation, and its own count of that prompt. The wall is not judged
/// as a ledger length divided by a ratio, which is a property of how much of the history was reasoning at one moment,
/// so it counts the provider's number and adds only what came after, sized the way it will be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WallAnchor {
    /// The transcript the count was taken on. A compaction forks a new one, and a
    /// count of the old conversation says nothing about the new one's size.
    pub(crate) transcript: String,
    /// The ledger length of the prompt the count belongs to - a row boundary.
    pub(crate) ledger: u64,
    /// The count. The provider's own when `measured`; otherwise the estimate that
    /// stands in for one after a fork, until a round on the new base measures.
    pub(crate) provider: u64,
    /// Whether `provider` came from the provider.
    pub(crate) measured: bool,
    /// The last measurement as a ratio of what was SENT: the sent-sized ledger tokens and the provider's count of one
    /// prompt, since a metered ledger is one token per byte. Every sent-sized delta goes through this ratio, carried
    /// across a fork, and it is `None` until something measured.
    pub(crate) scale: Option<(u64, u64)>,
}

impl WallAnchor {
    /// `sent` ledger tokens in the provider's units, through [`WallAnchor::scale`].
    fn convert(&self, sent: u64) -> u64 {
        match self.scale {
            Some((ledger, provider)) if ledger > 0 => {
                ((sent as u128 * provider as u128) / ledger as u128) as u64
            }
            _ => sent,
        }
    }
}

/// The sent-sized prompt tokens between two row boundaries, `[from, to)` - see
/// [`sent_since`].
#[allow(clippy::too_many_arguments)] // every one of these is a fact about ONE count, and a struct
fn sent_between(
    ledger: &letibot_tokencore::ledger::TokenLedger,
    items: &[TranscriptItem],
    sent: &[u64],
    from: u64,
    to: u64,
    late: u64,
    metered: bool,
    echo_reasoning: bool,
) -> u64 {
    sent_since(ledger, items, sent, from, late, metered, echo_reasoning).saturating_sub(sent_since(
        ledger,
        items,
        sent,
        to,
        late,
        metered,
        echo_reasoning,
    ))
}

/// The measured ratio for a prompt of `ledger_at` sent tokens counted as `provider` - `None`
/// on a local session, where the ledger is the prompt. `late` is the size of the late block
/// seated between the prefix and the rows. `sent` is the per-row sent sizes (see
/// [`sent_since`]); an empty slice means the ledger's own row counts.
#[allow(clippy::too_many_arguments)] // every one of these is a fact about ONE count, and a struct
pub(crate) fn sent_scale(
    ledger: &letibot_tokencore::ledger::TokenLedger,
    items: &[TranscriptItem],
    sent: &[u64],
    ledger_at: u64,
    late: u64,
    provider: u64,
    metered: bool,
    echo_reasoning: bool,
) -> Option<(u64, u64)> {
    if !metered || provider == 0 {
        return None;
    }
    let prefix = u64::from(ledger.prefix_len()) + late;
    let sent = prefix
        + sent_between(
            ledger,
            items,
            sent,
            prefix,
            ledger_at,
            late,
            metered,
            echo_reasoning,
        );
    (sent > 0).then_some((sent, provider))
}

/// One reading of how big this conversation is, in the units its wall is in  -
/// the provider's on a metered session, the ledger's on a local one (where the
/// two are the same count by construction: the ledger IS the prompt).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resident {
    /// The whole count. What the wall is judged on, and what a line prints.
    pub tokens: u64,
    /// The provider's own count at its last round, when `tokens` is built on one  -
    /// the number the head shows. `None` when nothing measured this transcript.
    pub measured: Option<u64>,
    /// What was appended after that count and will be sent, sized as sent.
    /// `tokens == measured + since` whenever `measured` is `Some`.
    pub since: u64,
}

impl Resident {
    /// The count's provenance, said once, in the line that prints the count, so the head's number and the wall's are
    /// visibly the same quantity. Empty when there is no measurement to relate to.
    pub fn basis(&self) -> String {
        match self.measured {
            Some(m) if self.since > 0 => {
                format!(" ({m} at the last round + {} appended since)", self.since)
            }
            Some(_) => " (the provider's count at the last round)".into(),
            None => String::new(),
        }
    }
}

/// What the prompt holds after `from` that the next request actually carries, in prompt tokens: the
/// provider-sized estimate of an append. `sent` is the per-row sent sizes, aligned with `items`; an
/// empty slice means the ledger's own row counts. On a metered session it drops what the request omits
/// (segment mark, unechoed reasoning); on a local one the request is the prompt. A row starting
/// before `from` is not counted. `from` and row offsets are prompt-space: the late block sits between
/// the prefix and the rows, so it shifts every row by `late`.
fn sent_since(
    ledger: &letibot_tokencore::ledger::TokenLedger,
    items: &[TranscriptItem],
    sent: &[u64],
    from: u64,
    late: u64,
    metered: bool,
    echo_reasoning: bool,
) -> u64 {
    let sent_at = |at: usize, row: &letibot_tokencore::ledger::LedgerRow| -> u64 {
        sent.get(at).copied().unwrap_or(u64::from(row.tok_len))
    };
    let mut at = u64::from(ledger.prefix_len());
    let mut total = 0u64;
    if !metered {
        // The local prompt IS the ledger, so every row after `from` is sent: sized as sent, so an
        // over-cap body an old store holds counts what the request carries rather than what was stored.
        if from < at + late {
            total += at + late - from;
        }
        for (i, row) in ledger.rows().iter().enumerate() {
            let n = sent_at(i, row);
            if at + late >= from {
                total += n;
            }
            at += n;
        }
        return total;
    }
    for (i, (row, item)) in ledger.rows().iter().zip(items).enumerate() {
        let n = sent_at(i, row);
        let after = at + late >= from;
        at += n;
        if !after {
            continue;
        }
        match item {
            TranscriptItem::Reasoning { .. } if !echo_reasoning => {}
            TranscriptItem::SegmentMark { .. } => {}
            _ => total += n,
        }
    }
    total
}

/// The sum of the per-row sent sizes, aligned with `items`; an empty `sent` is the ledger's own.
fn sent_total(ledger: &letibot_tokencore::ledger::TokenLedger, sent: &[u64]) -> u64 {
    ledger
        .rows()
        .iter()
        .enumerate()
        .map(|(at, row)| sent.get(at).copied().unwrap_or(u64::from(row.tok_len)))
        .sum()
}

/// A round's reasoning, as one text - every `Reasoning` item the round produced, in order, for
/// the context check. The engine streams reasoning as several items; one thought is judged
/// whole.
pub(crate) fn reasoning_text(items: &[TranscriptItem]) -> String {
    items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The resident count, rolled forward from `anchor` to the ledger as it stands. If the anchor is on this transcript
/// it is the provider's count plus what was sent since; if not, a fork replaced it, so the estimate starts over from
/// the new base and the anchor is re-based there, rather than dividing it by a ratio from another conversation.
#[allow(clippy::too_many_arguments)] // every one of these is a fact about ONE count, and a struct
pub(crate) fn roll_resident(
    anchor: &WallAnchor,
    transcript_now: &str,
    ledger: &letibot_tokencore::ledger::TokenLedger,
    items: &[TranscriptItem],
    sent: &[u64],
    late: u64,
    metered: bool,
    echo_reasoning: bool,
) -> (WallAnchor, Resident) {
    let len = u64::from(ledger.prefix_len()) + late + sent_total(ledger, sent);
    if anchor.transcript == transcript_now && anchor.ledger <= len {
        let since = anchor.convert(sent_since(
            ledger,
            items,
            sent,
            anchor.ledger,
            late,
            metered,
            echo_reasoning,
        ));
        return (
            anchor.clone(),
            Resident {
                tokens: anchor.provider + since,
                measured: anchor.measured.then_some(anchor.provider),
                since: if anchor.measured { since } else { 0 },
            },
        );
    }
    let prefix = u64::from(ledger.prefix_len()) + late;
    let tokens = anchor
        .convert(prefix + sent_since(ledger, items, sent, prefix, late, metered, echo_reasoning));
    (
        WallAnchor {
            transcript: transcript_now.to_string(),
            ledger: len,
            provider: tokens,
            measured: false,
            scale: anchor.scale,
        },
        Resident {
            tokens,
            measured: None,
            since: 0,
        },
    )
}

/// `0` is unbounded, which is the default. `usize::MAX` rather than a second loop shape, so there is one body and
/// one place a round is counted, since two loops to keep in step is how the reporting drifts. A named function because
/// this is the whole of infinity.
pub(crate) fn round_backstop(configured: usize) -> usize {
    match configured {
        0 => usize::MAX,
        n => n,
    }
}

/// Where an evicted body goes: the session's spill store, which is also what `read_spill` and
/// `recall` read. One store, so a compaction's bodies and a call's own overflow are one place
/// rather than two that a memory-pressure sweep would have to know about separately.
pub(crate) struct Spilled<'a>(pub(crate) &'a dyn letibot_tools::SpillStore);

impl letibot_turn::evict::BodyStore for Spilled<'_> {
    fn keep(&self, tool: &str, body: &[u8]) -> Option<String> {
        // A store that refuses is the unit's answer, not the harness's: the body stays in the
        // span, which is the safe half of the choice, and the record is asked about it.
        self.0.put(tool, body).ok()
    }
}

/// The running phase of a compaction someone asked for: what runs and on which model.
pub(crate) fn compacting_said(model: &str) -> String {
    format!(
        "summary turn on {model}: one record replaces the history when it lands, and the \
         conversation is kept either way"
    )
}

/// A rules-text move this session was not carried onto, and the one row that tells the model what
/// the new wording says. Kept by target fingerprint so a second build before the fold is said as
/// its own news rather than swallowed by the first.
pub(crate) struct RulesMove {
    /// The stale target this is about: the same fingerprint the re-seat and the card are keyed on.
    target: String,
    /// The tail row. Built once, because it is built from the two heads as they were then.
    line: String,
    /// Spent by the turn that said it.
    told: bool,
}

/// Whether a stale prompt moved only in its RULES TEXT: the same tool schemas, different
/// instructions. The split is the whole decision about what a live conversation is carried onto.
/// A schema is functional — a tool the model has never seen is one it cannot call, and a gone tool
/// must stop being advertised the turn it goes — so a move that touched one re-seats now. The
/// rules are guidance, and guidance reaches a live conversation at the tail and at the fold: see
/// [`Harness::defer_rules_move`]. A move that changed neither is a notes fingerprint moving in a
/// head that no longer carries notes, and it falls through to the old path rather than being
/// trusted to this function's silence.
pub(crate) fn rules_only_move(was: &StablePrefix, next: &StablePrefix) -> bool {
    was.tools_json == next.tools_json
        && instructions_of(&was.system) != instructions_of(&next.system)
}

/// The rules text as comparable lines: trimmed, no blanks. A section heading is a line like any
/// other, because a reworded heading is a change to what the rules say.
fn rule_lines(s: &str) -> Vec<&str> {
    s.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
}

/// What a new build's rules say that the seated ones did not, as the tail row that reaches the
/// model instead of a re-prefill: the lines that differ, `+` for what the build added and `-` for
/// what it took away. Capped, because a row the model has to read is paid for every turn after it:
/// a rules rewrite bigger than this is the fold's to deliver, and the row says so.
fn moved_rules_line(was: &str, now: &str) -> String {
    const CAP: usize = 12;
    let (before, after) = (rule_lines(was), rule_lines(now));
    let added: Vec<&str> = after
        .iter()
        .copied()
        .filter(|l| !before.contains(l))
        .collect();
    let gone: Vec<&str> = before
        .iter()
        .copied()
        .filter(|l| !after.contains(l))
        .collect();
    let mut out = String::from(
        "[prompt] The build's rules changed since this conversation was seated. The prompt in \
         front of you is the one it was seated with and stays byte-identical; the new wording \
         lands at the next fold. What it says:",
    );
    for l in added.iter().take(CAP) {
        out.push_str(&format!("\n  + {l}"));
    }
    if added.len() > CAP {
        out.push_str(&format!("\n  + … and {} more", added.len() - CAP));
    }
    for l in gone.iter().take(CAP) {
        out.push_str(&format!("\n  - {l}"));
    }
    if gone.len() > CAP {
        out.push_str(&format!("\n  - … and {} more", gone.len() - CAP));
    }
    out
}

#[cfg(test)]
mod moved_rules_tests {
    use super::*;

    fn head(system: &str, tools: &[&str]) -> StablePrefix {
        StablePrefix {
            system: system.into(),
            tools_json: tools.iter().map(|t| (*t).to_string()).collect(),
        }
    }

    #[test]
    fn a_reworded_rule_is_a_rules_move() {
        assert!(rules_only_move(
            &head("old rule", &["[tool]"]),
            &head("new rule", &["[tool]"])
        ));
    }

    #[test]
    fn a_moved_or_grown_schema_is_not() {
        // The gone half and the grown half both matter: a tool the prompt still advertises is a
        // tool the model will call, and a field it has not seen is a call it gets wrong.
        assert!(!rules_only_move(
            &head("same rule", &["[tool]"]),
            &head("same rule", &[])
        ));
        assert!(!rules_only_move(
            &head("same rule", &["[tool]"]),
            &head("same rule", &["[tool]", "[tool2]"])
        ));
        assert!(!rules_only_move(
            &head("same rule", &["[tool] {a}"]),
            &head("same rule", &["[tool] {a, b}"])
        ));
    }

    #[test]
    fn a_move_of_neither_is_not_a_rules_move() {
        assert!(!rules_only_move(
            &head("same rule", &["[tool]"]),
            &head("same rule", &["[tool]"])
        ));
    }

    #[test]
    fn a_rewording_shows_both_spellings() {
        let line = moved_rules_line(
            "You work on a worktree branch: commit your work there.",
            "A worktree branch is landed by the merge queue; never push or merge one yourself.",
        );
        assert!(line.starts_with("[prompt] "), "{line}");
        assert!(line.contains("+ A worktree branch is landed"), "{line}");
        assert!(line.contains("- You work on a worktree branch"), "{line}");
    }

    #[test]
    fn a_long_rewrite_is_said_as_a_count_not_a_dump() {
        let was: String = (0..40)
            .map(|i| format!("old rule {i}\n"))
            .collect::<Vec<_>>()
            .join("");
        let now: String = (0..40)
            .map(|i| format!("new rule {i}\n"))
            .collect::<Vec<_>>()
            .join("");
        let line = moved_rules_line(&was, &now);
        assert!(line.contains("+ new rule 0"), "{line}");
        assert!(!line.contains("+ new rule 12"), "{line}");
        assert!(line.contains("and 28 more"), "{line}");
        assert!(
            line.lines().count() <= 2 + 2 * 13,
            "{} lines",
            line.lines().count()
        );
    }
}
