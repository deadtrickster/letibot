//! Model switching: `/models`, a provider swap, a declared local model and the way back. The
//! endpoints, vocabularies and windows a session moves between, and what each switch owes the one
//! before it.
use super::*;
use letibot_tokencore::store::{IntentKind, Join, NewIntent};

/// How many models the card's recent group holds: enough to reach the last few choices, few enough
/// that the group never costs the providers their room on a 45-line screen.
pub(crate) const RECENT_MODELS: usize = 5;

/// The daemon's own server, exactly as this session's daemon was started against it: what `/models local` returns
/// to. Captured at open, before any switch can move anything, since a switch overwrites the fields this holds. The
/// vocabulary and wiring are the `Arc`s `Parts` opened with, so a return re-seats that pair.
#[derive(Clone)]
pub(crate) struct OwnServer {
    pub(crate) endpoint: Endpoint,
    pub(crate) model: String,
    /// The GGUF the daemon started on, or `None` when it started on the byte vocabulary. `vocab`
    /// below holds the thing itself either way, and its `source()` is the honest name for both.
    pub(crate) vocab_gguf: Option<PathBuf>,
    pub(crate) dialect: crate::dialect::Dialect,
    pub(crate) media_marker: Option<String>,
    pub(crate) sampling: serde_json::Value,
    pub(crate) vocab: Arc<Vocab>,
    pub(crate) wiring: Arc<Wiring>,
}

/// The sentence a superseded request leaves behind - its asker's wait ends with the daemon's
/// own words rather than with the new requester's.
pub(crate) fn superseded(name: &str) -> String {
    format!(
        "the `{name}` confirmation was superseded by a newer request before anybody answered \
         it, so nothing changed; the newer one is on the screen now"
    )
}

/// When a switch the operator asked for takes effect, relative to the turn in flight. One enum
/// for the daemon's three moments; the line's words are [`crate::slash::ModelsWhen`]'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum SwitchWhen {
    /// Where the prompt span closes: `/models X` typed with a name, the card's default, a fallback.
    #[default]
    TurnEnd,
    /// At the next round boundary: the call in flight and its tool calls finish, and the next call
    /// goes to the new model - the fallback's move, with an operator's ask behind it.
    NextRound,
    /// The call in flight is cancelled and the round asked again on the new model, once; what the
    /// turn already produced stays.
    Now,
    /// At the session's next fold: the model the session is ON writes the summary turn, and the
    /// switch stands right after the fold lands, so the new model's first request is the round that
    /// goes on the compacted base. A session that never compacts never makes this switch.
    OnCompaction,
}

impl SwitchWhen {
    /// How the settings row spells it for a head, which reads the fact and never the sentence.
    pub(crate) fn word(self) -> &'static str {
        match self {
            SwitchWhen::TurnEnd => "turn-end",
            SwitchWhen::NextRound => "next-round",
            SwitchWhen::Now => "now",
            SwitchWhen::OnCompaction => "on-compaction",
        }
    }

    /// The moment a `/models` line's when-word names. `None` for a word that is not a moment - the ask,
    /// and a plain typed line, which keeps the base path and its reply row.
    pub(crate) fn of_line(when: crate::slash::ModelsWhen) -> Option<Self> {
        match when {
            crate::slash::ModelsWhen::Unasked | crate::slash::ModelsWhen::Ask => None,
            crate::slash::ModelsWhen::TurnEnd => Some(SwitchWhen::TurnEnd),
            crate::slash::ModelsWhen::NextRound => Some(SwitchWhen::NextRound),
            crate::slash::ModelsWhen::Now => Some(SwitchWhen::Now),
            crate::slash::ModelsWhen::OnCompaction => Some(SwitchWhen::OnCompaction),
        }
    }

    /// The moment in a sentence, for the row that says a switch was not made at it.
    fn missed(self) -> &'static str {
        match self {
            SwitchWhen::TurnEnd => "as the turn ended",
            SwitchWhen::NextRound => "at a round boundary",
            SwitchWhen::Now => "by cancelling a call",
            SwitchWhen::OnCompaction => "at a fold",
        }
    }

    /// The settings row's value for a pending switch, or `None` with nothing pending. The head
    /// reads `when` off this and the sentence off the warning: one is a fact it can re-read, the
    /// other is said once.
    pub(crate) fn row(
        pending: Option<&PendingSwitch>,
    ) -> Option<letibot_sessionlog::protocol::SettingRow> {
        let p = pending?;
        Some(Self::row_for(&p.model, p.when))
    }

    /// The same row for a switch that is not a [`PendingSwitch`] yet: a `next-round` or `now` line
    /// the steering poll has taken up stands in the ask's stash, and until its moment comes it is
    /// the same fact in the same row - so a head's pending line and a parent's `task_result` row
    /// agree whichever door took the line.
    pub(crate) fn row_for(
        target: &str,
        when: SwitchWhen,
    ) -> letibot_sessionlog::protocol::SettingRow {
        letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::MODELS_PENDING_KEY.into(),
            value: target.to_string(),
            source: "a switch waiting for its moment".into(),
            editable: String::new(),
            choices: vec![when.word().to_string()],
            tools: Vec::new(),
        }
    }
}

/// A switch waiting for its moment in the turn in flight: recorded, said, and applied where that
/// moment comes - see [`SwitchWhen`]. A switch taken inside a failing round re-issues that round on
/// the new model carrying the rest of the old one's turn, which the new model refuses.
pub(crate) struct PendingSwitch {
    /// The `pending_intent` row this switch is, when one was written: what a daemon that dies
    /// before the turn ends leaves for the next one (`restore_pending_switch`). `None` without a
    /// store or when the row was refused - the switch still waits in memory as it always did.
    id: Option<i64>,
    /// The argument [`Harness::set_provider`] will be given when the moment comes: `Some` is a
    /// metered provider, `None` the daemon's own server.
    pub(crate) choice: Option<crate::config::ProviderConfig>,
    /// The model it lands on, in `/models`' spelling (`deepseek/deepseek-flash`, `local`), read
    /// when it was recorded - so the sentence that says what will happen does not have to build
    /// the provider to name it.
    pub(crate) model: String,
    /// When it takes.
    pub(crate) when: SwitchWhen,
    /// A `[fallback]` move recorded it; nobody chose it. Every other pending switch is a person's
    /// or a seat's choice, which a limit's move must not replace.
    pub(crate) forced: bool,
}

impl PendingSwitch {
    /// A switch for a moment, with no sentence of its own: applied where it is read.
    pub(crate) fn at(
        choice: Option<crate::config::ProviderConfig>,
        model: String,
        when: SwitchWhen,
    ) -> Self {
        PendingSwitch {
            id: None,
            choice,
            model,
            when,
            forced: false,
        }
    }
}

/// What a `model_switch` intent carries: the target in `/models`' spelling, and the provider WITHOUT
/// its key. A one-off `--api-key` is a secret and stays out of the store; the daemon resolves the key
/// where the switch is made, as it does for any `/models`.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SwitchPayload {
    pub target: String,
    pub provider: Option<SavedProvider>,
    /// When the switch stands. Absent in a row written before the moments existed, and then the
    /// turn's end - which is what every typed line meant, and what such a row meant too.
    #[serde(default)]
    pub when: SwitchWhen,
}

/// A provider as the store may keep it: name, model and thinking - never the key.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedProvider {
    pub name: String,
    pub model: Option<String>,
    pub thinking: bool,
}

impl SwitchPayload {
    fn of(
        choice: &Option<crate::config::ProviderConfig>,
        target: &str,
        when: SwitchWhen,
    ) -> SwitchPayload {
        SwitchPayload {
            target: target.to_string(),
            provider: choice.as_ref().map(|pc| SavedProvider {
                name: pc.name.clone(),
                model: pc.model.clone(),
                thinking: pc.thinking,
            }),
            when,
        }
    }

    /// The `set_provider` argument this names, its key left for the daemon to resolve.
    fn into_choice(self) -> Option<crate::config::ProviderConfig> {
        self.provider.map(|p| crate::config::ProviderConfig {
            name: p.name,
            model: p.model,
            api_key: None,
            thinking: p.thinking,
        })
    }
}

/// The target a `model_switch` row names, or `?` for a payload this build cannot read.
fn target_of(payload: &str) -> String {
    serde_json::from_str::<SwitchPayload>(payload)
        .map(|p| p.target)
        .unwrap_or_else(|_| "?".into())
}

/// What a switch to a door this session has never been sent to costs: the prompt's size, the
/// model, and why it is cold. The reason is the whole point of the sentence - a prefix cache belongs
/// to a DOOR, so `no request of this session has gone to <authority>` is exactly why the bytes are
/// uncached there, and it is a fact this daemon holds rather than a guess about a vendor's cache.
/// Nothing is said for a door this session has been sent to: it may hold the prefix or may have
/// dropped it, and neither is this build's to claim.
pub(crate) fn cold_prefill_said(model: &str, door: &str, tokens: u64) -> String {
    format!(
        "{tokens} tokens go to {model} uncached: no request of this session has gone to {door}, so \
         the whole prompt is a cold prefill there.",
        tokens = crate::context_claim::grouped(tokens)
    )
}

/// The model a `set_provider` argument would land on, in [`Harness::model_name`]'s spelling
/// (`deepseek/deepseek-flash`, `local`), so a pending switch can be named and compared with what
/// answers now without building a provider for it.
pub(crate) fn model_name_of(choice: &Option<crate::config::ProviderConfig>) -> String {
    match choice {
        None => "local".to_string(),
        Some(pc) => match &pc.model {
            Some(m) => format!("{}/{m}", pc.name),
            None => pc.name.clone(),
        },
    }
}

/// The sentence a failed switch earns, apart from [`Harness::switch_back_notice`] so the wording
/// and the command are testable without a session, a store and a provider. The command is spelled
/// the way `/models` takes it, because the daemon already knows which of five spellings it wants.
pub(crate) fn switch_back_said(previous: &str, now: &str, code: u16) -> String {
    format!(
        "the first round on `{now}` was refused by the provider (http {code}). Nothing this \
         turn produced is lost and the conversation is unchanged: `/models {previous}` takes \
         this session back to `{previous}`, and the next turn goes there."
    )
}

/// What a command file's one-turn model switch goes back to.
pub struct TurnModelBack {
    provider: Option<crate::config::ProviderConfig>,
}

/// The model a session switched away from, kept until a round proves the new one answers: the fact that makes a failed
/// switch recoverable by the person who typed it. Held in `model_name`'s spelling, which is what `/models` takes, so the
/// notice's command is not a second name to translate.
pub(crate) struct SwitchBack {
    /// What answered before the switch: `deepseek/deepseek-flash`, `local`.
    previous: String,
}

impl Harness {
    pub fn attach_oracle(&mut self, endpoint: Endpoint) -> Result<String, String> {
        self.cfg.oracle = Some(endpoint.clone());
        let advisor = model_adjudicator(&self.cfg, "`/supervise`", Some(self.hub.clone()))
            .map_err(|e| e.to_string())?;
        // `/supervise` turns the guard on; it does not choose WHICH guard, so this follows
        // `[gatekeeper] via` like the open does - and on a box whose GPU is down, the shadow is
        // what keeps the session from asking a card each call.
        let advisor: std::sync::Arc<dyn Adjudicator> =
            match (self.cfg.guard_via(), self.shadow_adjudicator()) {
                (crate::guard_via::Via::Both, Some(shadow)) => {
                    std::sync::Arc::new(crate::guard_via::EndpointThenShadow::new(
                        std::sync::Arc::from(advisor),
                        shadow,
                    ))
                }
                _ => std::sync::Arc::from(advisor),
            };
        self.gate().attach_advisor(advisor)?;
        Ok(format!(
            "guard model at {} for this session. To make it the default, put it in \
             {}:\n  [gatekeeper]\n  endpoint = \"{}\"",
            endpoint.authority(),
            letibot_provider::keys::config_file().display(),
            endpoint.authority()
        ))
    }

    /// Switch to a model this fleet hosts: a `[model."..."]` block with an address, and `local` in every sense that
    /// matters, so this takes the local path with `provider` cleared. The engine tokenizes HERE, so other weights are only
    /// safe through a fork re-rendered under their vocabulary and dialect, and weights matching no dialect are refused.
    pub fn set_local_model(
        &mut self,
        m: &letibot_provider::keys::LocalModel,
    ) -> Result<String, HarnessError> {
        let want = parse_local_url(&m.url)
            .map_err(|e| HarnessError::Setup(format!("[model.\"{}\"] {e}", m.name)))?;
        // One `/props` probe decides the whole switch, before anything moves, so a refusal leaves
        // the session exactly as it was. The daemon's own vocabulary is optional, and without one
        // nothing can be the SAME weights as a vocabulary that does not exist.
        // The vocabulary's family travels with the probe: it is what decides when the template the
        // server reports answers no dialect. A daemon with no vocabulary has none to offer, so such
        // a target is refused for it rather than guessed at.
        let family = self.cfg.vocab_gguf.is_some().then_some(self.cfg.dialect);
        let switch = local_switch_decision(&want, m, self.cfg.vocab_gguf.as_deref(), family)
            .map_err(HarnessError::Setup)?;

        // Off any metered provider first, and by its own door, so the ledger scale and the restored window are handled
        // where that is understood. Its report is discarded, since it describes a move to the daemon's own server, a
        // waypoint here. The other-weights arm withholds that door's re-seat so one decision does not pay two prefills.
        let before = self.model_name();
        let out = match switch {
            LocalSwitch::SameWeights => {
                // The UNGATED door: this is a waypoint on the road to a fleet model, not a switch the operator asked
                // for, and the gated door would see a prompt in flight, record `local` as pending and then move the
                // endpoint under it. A fleet switch cannot arrive inside a turn anyway.
                self.set_provider_now(None, false)?;
                self.move_local_endpoint(&want, m)
            }
            LocalSwitch::OtherWeights {
                props,
                dialect,
                gguf,
                unmatched_template_sha,
            } => {
                self.set_own_server(false)?;
                self.set_local_model_weights(&want, m, props, dialect, unmatched_template_sha, gguf)
            }
        };
        if out.is_ok() && self.model_name() != before {
            self.start_warm_up();
        }
        out
    }

    /// The address move a same-weights switch is: the engine, the dialect and the conversation all
    /// stay, and only where turns are posted changes. Split from [`Harness::set_local_model`] so the
    /// arm that changes nothing but the address reads as exactly that.
    fn move_local_endpoint(
        &mut self,
        want: &Endpoint,
        m: &letibot_provider::keys::LocalModel,
    ) -> Result<String, HarnessError> {
        // The engine is what actually holds the address: `cfg.endpoint` is the record and
        // `engine.endpoint` is where `/completion` is posted. Writing one and not the other is how a
        // switch reports a move it did not make.
        self.cfg.endpoint = want.clone();
        self.engine.endpoint = want.clone();
        self.cfg.model = m.model.clone();
        self.engine.model = m.model.clone();
        if !m.profile.sampling.is_empty() {
            let sampling = serde_json::Value::Object(m.profile.sampling.clone());
            self.cfg.sampling = sampling.clone();
            self.engine.sampling = sampling;
        }
        // A different box is a different KV cache and a different window, so a ratio measured on the
        // old one is not evidence about this one - nor is one measured on a cloud model, whose count
        // is not this ledger's.
        self.cfg.ledger_scale = None;
        self.cfg.carried_scale = None;
        let moved = self.retune_window_local(want, &m.name, m.profile.window);
        let line = format!(
            "turns go to `{}` at {} from the next one on (fleet, no meter){}{moved}",
            m.model,
            want.authority(),
            if m.profile.sampling.is_empty() {
                String::new()
            } else {
                format!(", sampling {}", render_sampling(&m.profile.sampling))
            }
        );
        // The endpoint moved, so the door the turns go through moved with it.
        self.note_the_model_door();
        Ok(line)
    }

    /// Say on the status row that the conversation is being re-rendered for other weights, and
    /// when it is done. It holds the worker, so a prompt sent meanwhile reads `queued behind` this
    /// rather than a bare `queued` that looks like a hang.
    fn say_rerendering(&self, items: usize, done: bool) {
        let total = items as u64;
        self.hub.publish(letibot_sessionlog::SessionEvent::Filling {
            what: "re-rendering the conversation for the new weights".into(),
            unit: "items".into(),
            done: if done { total } else { 0 },
            total,
        });
    }

    /// The cross-weights switch: the arm that makes `/models local.glm` work from a daemon started on the qwen
    /// weights. The order is what leaves a session that still works on failure: vocabulary loaded, fork written, engine
    /// moved last.
    fn set_local_model_weights(
        &mut self,
        want: &Endpoint,
        m: &letibot_provider::keys::LocalModel,
        props: letibot_turn::serving::ServedProps,
        dialect: crate::dialect::Dialect,
        // Set when the served template matched no dialect and `dialect` came from the vocabulary's
        // family instead: its sha, for the warning. `None` when the template or the block settled it.
        unmatched_template_sha: Option<String>,
        gguf: std::path::PathBuf,
    ) -> Result<String, HarnessError> {
        if self.store.is_none() {
            return Err(HarnessError::Setup(format!(
                "switching to the other weights at {} re-renders this conversation \
                 into a fork, and a fork needs a store to write it to; this session \
                 has none, so the weights, the dialect and the address were all left \
                 alone",
                want.authority()
            )));
        }
        // The GGUF `/props` named is a path on the box that RUNS the server, and this box
        // tokenizes. Refused with the path rather than hunted by basename: a basename hunt that
        // found the wrong file would be this switch's own corruption, committed by its own fix.
        if !gguf.is_file() {
            return Err(HarnessError::Setup(format!(
                "{} serves weights at `{}` (its /props answer), and that is not a file \
                 this box can read. A switch tokenizes here and sends ids, so it needs \
                 those weights' GGUF on THIS box — mount or link it at that path (the \
                 first shard of a split model is enough) and switch again. Nothing was \
                 changed.",
                want.authority(),
                gguf.display()
            )));
        }
        let old_dialect = self.cfg.dialect;
        // What tokenizes NOW, read before the engine below replaces it: a GGUF's
        // path, or `bytes:<hash>` for a daemon that started with no GGUF of its
        // own - which is exactly the daemon this arm is new for.
        let old_gguf = self.engine.vocab().source().to_string();
        let was_tokens = self.session.prompt_len();

        // The vocabulary of the weights that will answer: the second a process ever loads, and
        // CPU-only by the shim's own construction, which is what lets a daemon already holding one
        // model's weights load another's tokenizer.
        let vocab = Arc::new(load_gguf(&gguf).map_err(|e| {
            HarnessError::Setup(format!(
                "loading the vocabulary at `{}`, which {}'s /props named: {e}. A \
                 switch tokenizes here and sends ids, so it needs that file on this \
                 box. Nothing was changed.",
                gguf.display(),
                want.authority()
            ))
        })?);
        let wiring = Arc::new(dialect.wiring(self.cfg.effort.as_deref()));
        let sampling = if m.profile.sampling.is_empty() {
            self.cfg.sampling.clone()
        } else {
            serde_json::Value::Object(m.profile.sampling.clone())
        };
        // Resolving the dialect's control and stop tokens against the target's
        // vocabulary is the fit check `open` runs at daemon start; refused here
        // for the same reason - at runtime a mismatch is silent.
        let mut engine = TurnEngine::new(
            vocab.clone(),
            wiring.renderer.clone(),
            wiring.parser.clone(),
            want.clone(),
            letibot_backend::BackendCaps::OWN_SERVER,
            m.model.clone(),
            sampling.clone(),
        )
        // A reseat moves the weights, not the conversation: the same session id keys the new
        // instance's cache, so the router keeps this conversation where its prefix is.
        .map(|e| e.with_session(&self.cfg.session_id))
        .map_err(|e| {
            HarnessError::Setup(format!(
                "the {} dialect does not fit the vocabulary at `{}`: {e}. Every \
                 control token and stop literal must resolve to exactly one vocab \
                 entry — a mismatch is a dialect/weights pairing error, refused now \
                 because at runtime it is silent. Nothing was changed.",
                dialect.name(),
                gguf.display()
            ))
        })?;
        engine.media_marker = props.media_marker.clone();

        // The fork's prefix, keyed by the NEW dialect's template sha: that is the key a resume
        // checks before reusing a rendering, so this row is what stops another dialect's cache row
        // being reused, here or by a daemon that resumes the session later. The notes are re-read
        // here rather than carried from `cfg.system`: this fork re-renders message 0 anyway, so a
        // notes change rides it instead of asking for a re-seat of its own.
        let next = StablePrefix {
            system: self.system_with_live_notes_measured(engine.vocab()),
            tools_json: crate::harness::open::head_tools_json(
                &wiring,
                &self.runtime.registry,
                // The fleet entry's own word if its `[model."NAME"]` block said one, the door's
                // otherwise: this is the one switch that moves the session to a model the door entry
                // does not name, and the shape must follow whatever is about to answer.
                crate::harness::open::room_shape_for(&self.cfg, &m.name),
            ),
        };
        let measured = engine
            .open(&format!("{}#switch-probe", self.cfg.session_id), &next)
            .map_err(|e| HarnessError::Setup(format!("rendering the new prompt: {e}")))?;
        let rec = StablePrefixRecord {
            dialect_sha: hex32(&wiring.spec().template_sha),
            system: next.system.clone(),
            tools_json: next.tools_json.clone(),
            tokens: measured.ledger.prefix_tokens().to_vec(),
            h_init: measured.ledger.h_init(),
            vocab_source: gguf.display().to_string(),
            effort: self.cfg.effort.clone(),
        };
        drop(measured);
        let next_id = self
            .store
            .as_ref()
            .expect("refused at the top of this method")
            .put_stable_prefix(&rec)
            .map_err(|e| HarnessError::Store(e.to_string()))?;

        // The engine moves first, because the fork below renders with `self.engine`, and the fork is
        // the first thing that can no longer fail cheaply.
        self.engine = engine;
        // The counter the notes pane measures with moves too: the section is assembled with the
        // engine's own vocabulary, so a pane measuring with the one this session OPENED on would
        // disagree with the prompt about which notes are whole.
        self.note_vocab = vocab.clone();
        self.render = wiring.clone();
        self.cfg.dialect = dialect;
        self.cfg.vocab_gguf = Some(gguf.clone());
        self.cfg.endpoint = want.clone();
        self.cfg.model = m.model.clone();
        self.cfg.sampling = sampling;
        self.cfg.media_marker = props.media_marker.clone();
        self.cfg.ledger_scale = None;
        // The new weights count their own tokens: an estimate carried from a cloud model
        // would be a conversion of a local count into something it is not.
        self.cfg.carried_scale = None;

        // The conversation, re-rendered whole under the new pair: the items are dialect-neutral,
        // while the tokens were a cache of one rendering - the same rationale the resume fork is
        // built on.
        let items = self.session.items.clone();
        let outcome = CompactionOutcome {
            turn_id: format!("{}#weights", self.transcript_id),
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
        self.say_rerendering(items.len(), false);
        let forked = self.fork_to_summary(
            &outcome,
            Some(&next),
            Some(&next_id),
            ForkTail {
                items: &items,
                split: None,
                because: "",
            },
        );
        self.compacting = false;
        self.say_rerendering(items.len(), true);
        let fork = forked?;
        self.adopt_reseat(Some((next, next_id)));

        // A different box is a different KV cache and a different window; the
        // ratio measured on the old one is not evidence about this one, and the
        // conversation just changed size under it anyway.
        let moved = self.retune_window_local(want, &m.name, m.profile.window);
        // Said twice: a red warning in the log for whoever watches the session, and a
        // sentence in the line for whoever ran the picker. A fallback that passes in silence is how
        // a wrong dialect becomes normal.
        let mut note = String::new();
        if let Some(sha) = unmatched_template_sha.as_deref() {
            let why = format!(
                "{} serves a chat template that matches no dialect this tree drives (sha {sha}): \
                 took the {} dialect from the vocabulary this session tokenizes for \
                 (`{old_gguf}`), whose control tokens it resolved, and they resolve in the weights \
                 now loaded. Pin it with `dialect = \"{}\"` in [model.\"{}\"], or fix the template.",
                want.authority(),
                dialect.family(),
                dialect.family(),
                m.name
            );
            self.hub.warn("dialect_family_fallback", why.clone());
            note = format!(" — {why}");
        }
        let line = format!(
            "turns go to `{}` at {} from the next one on (fleet, no meter). Weights \
             changed — `{}` → `{}`, dialect {} → {} — so this conversation's {} \
             item(s) were re-rendered for them: {} → {} tokens, fork {}, one cold \
             prefill on the next turn{}{}{}",
            m.model,
            want.authority(),
            old_gguf,
            gguf.display(),
            old_dialect.name(),
            dialect.name(),
            items.len(),
            was_tokens,
            fork.base_tokens,
            fork.transcript_id,
            if m.profile.sampling.is_empty() {
                String::new()
            } else {
                format!(", sampling {}", render_sampling(&m.profile.sampling))
            },
            moved,
            note
        );
        self.publish_settings();
        // The weights moved, so the door the turns go through moved with it.
        self.note_the_model_door();
        Ok(line)
    }

    /// Point `context_window` at the box that will answer: the fleet half of `retune_window`, reading the server rather
    /// than the catalogue. The window does not travel with matching weights, since two servers holding one GGUF can be
    /// started at different `n_ctx`, and a server that will not report one leaves the window `None`, which is said.
    fn retune_window_local(&mut self, want: &Endpoint, name: &str, stated: Option<u64>) -> String {
        // Remembered on the way out, so `/models local` restores the server this
        // daemon was started against rather than keeping another box's number. Same
        // write site and same mirror as `retune_window`, so the two cannot disagree.
        if self.local_window.is_none() {
            self.local_window = Some(self.cfg.context_window);
            if let Ok(mut g) = self.local_window_cell.lock() {
                *g = self.local_window;
            }
        }
        let was = self.cfg.context_window;
        // A stated window beats the probe, as `--context-window` beats `/props` at startup: the
        // operator naming a number is them telling the daemon something it cannot work out, and the
        // case the key exists for is a proxy whose `/props` answers about itself.
        let now = stated.or_else(|| letibot_turn::serving::served_ctx(want));
        self.cfg.context_window = now;
        match now {
            Some(w) if Some(w) == was => String::new(),
            Some(w) => {
                // A local endpoint counts with the ledger's own vocabulary, so no conversion
                // applies and `window_moved` leaves the figure alone.
                self.cfg.context_window = Some(w);
                window_moved(&self.cfg, was, w, self.session.prompt_len() as u64)
            }
            None => format!(
                ". {} did not report an n_ctx, so there is no wall to plan against — \
                 put a window on [model.\"{name}\"] or expect no compaction",
                want.authority()
            ),
        }
    }

    /// Ask the operator for the key `key_wanted` names, and make it the session's provider: the masked card is the
    /// sudo password's, so the key reaches providers.toml and nowhere else. Refuses at once when no head that answers
    /// decisions is attached, and a key providers.toml could not hold is asked for again, with `why` as the reason.
    pub(crate) fn obtain_key(&mut self, why: Option<String>) -> Result<(), HarnessError> {
        let Some(pc) = self.key_wanted.clone() else {
            return Ok(());
        };
        let preset =
            letibot_provider::registry::lookup(&pc.name, self.cfg.providers_file.as_deref())
                .map_err(HarnessError::Setup)?;
        // The session's own file when it named one, so a key never lands in the box's file for a
        // door that file does not carry.
        let file = self.cfg.providers_file_path();
        if self.hub.deciding_heads().is_empty() {
            return Err(HarnessError::Setup(format!(
                "no key for `{name}`, and no head is attached to ask for one. Set ${env}, or put \
                 `key = \"…\"` under [{name}] in {file}",
                name = pc.name,
                env = preset.key_env,
                file = file.display(),
            )));
        }
        let mut reason = why;
        for _ in 0..3 {
            // The prompt is persisted with the request (the secret never is), so it says
            // where the key goes and nothing it should not.
            let prompt = format!(
                "{name} needs an API key. It is saved to {file} (mode 0600, under [{name}]) \
                 and this session's turns go to {name}.{again}",
                name = pc.name,
                file = file.display(),
                again = reason
                    .as_deref()
                    .map(|r| format!(" Asking again: {r}"))
                    .unwrap_or_default(),
            );
            let deadline = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| (d + KEY_PATIENCE).as_millis() as u64)
                .unwrap_or(0);
            // An empty `command` is what tells a head this is not sudo's card. It goes through
            // the hub rather than the vault: a provider key is written to a file and must never
            // be answerable from a window a later command could find.
            let want = letibot_sessionlog::vault::SecretWant {
                prompt,
                ..Default::default()
            };
            let (req_id, rx) = self.hub.request_secret(&want, deadline);
            let given = match rx.recv_timeout(KEY_PATIENCE) {
                Ok(Some((key, _keep))) => Some(key),
                Ok(None) => None,
                Err(_) => {
                    self.hub
                        .abandon_secret(&req_id, "nobody, before the deadline");
                    None
                }
            };
            let Some(key) = given.map(|k| k.trim().to_string()) else {
                return Err(HarnessError::Setup(format!(
                    "no key was given for `{name}`, so this turn did not run and nothing was \
                     sent. Send the message again to be asked again, or set ${env}, or put \
                     `key = \"…\"` under [{name}] in {file}",
                    name = pc.name,
                    env = preset.key_env,
                    file = file.display(),
                )));
            };
            if let Some(bad) = unsavable_key(&key) {
                reason = Some(format!("that key was not saved — {bad}."));
                continue;
            }
            letibot_provider::keys::store_key(Some(&file), &pc.name, &key).map_err(|e| {
                HarnessError::Setup(format!("saving the key to {}: {e}", file.display()))
            })?;
            // The first key on a box also chooses the default, so the next `letibot` starts here
            // without a flag. Only when there is none: an existing choice is the operator's.
            let mut made_default = false;
            if let Ok(None) = letibot_provider::keys::default_choice(Some(&file)) {
                made_default =
                    letibot_provider::keys::set_default(Some(&file), &pc.name, pc.model.as_deref())
                        .is_ok();
            }
            self.key_wanted = None;
            self.set_provider(Some(pc.clone()))?;
            self.hub.warn(
                "provider_key_saved",
                format!(
                    "the key for {name} is saved in {file}{default}; this session's turns go to \
                     {name}",
                    name = pc.name,
                    file = file.display(),
                    default = if made_default {
                        format!(", and [default] provider = \"{}\" is set", pc.name)
                    } else {
                        String::new()
                    },
                ),
            );
            return Ok(());
        }
        Err(HarnessError::Setup(format!(
            "no usable key for `{}` after three tries: {}",
            pc.name,
            reason.unwrap_or_default()
        )))
    }

    /// Switch what answers this session's turns, underneath the conversation: `None` is the local server, and the
    /// transcript, ledger and tools are untouched. In flight the request is PENDING, since a mid-round switch re-issues
    /// the round carrying the rest of the old turn. A provider built for the model already on is a rebuild, not a switch.
    /// This is the EXPLICIT door (`/models` at a head, a lead's `leticode_model`): it always applies, and a full target
    /// door only means the round waits for a seat there (the operator's ruling, 2027-01-02).
    pub fn set_provider(
        &mut self,
        choice: Option<crate::config::ProviderConfig>,
    ) -> Result<String, HarnessError> {
        self.enter_door(choice, false, true)
    }

    /// [`Harness::set_provider`] for a move nobody chose - a `[fallback]`'s way home, a limit's own
    /// move back: the one door still refused when the target door's server says every seat works.
    pub(crate) fn set_provider_unasked(
        &mut self,
        choice: Option<crate::config::ProviderConfig>,
    ) -> Result<String, HarnessError> {
        self.enter_door(choice, false, false)
    }

    /// [`Harness::set_provider`]; `coming_back` is a resume's return to the door the session was on,
    /// and `asked` is whether a person or a seat chose the move - an explicit switch applies onto a
    /// full door, an automatic one is refused there.
    fn enter_door(
        &mut self,
        choice: Option<crate::config::ProviderConfig>,
        coming_back: bool,
        asked: bool,
    ) -> Result<String, HarnessError> {
        if self.prompt_in_flight.load(Ordering::SeqCst) {
            let target = model_name_of(&choice);
            if target != self.model_name() {
                return Ok(self.pend_switch_at_said(
                    choice,
                    target,
                    SwitchWhen::TurnEnd,
                    true,
                    !asked,
                ));
            }
            // Choosing the model already on while a switch waits is the way to call it off: the
            // turn ends on this model, and so does every turn after it. The switch card's cancel
            // option takes this same door, so a called-off switch has one spelling in the tree.
            if let Some(said) = self.call_off_the_pending_switch("the model already on was chosen")
            {
                return Ok(said);
            }
        }
        // A switch made between turns replaces one that waits - one a daemon brought back from the
        // store after a restart, when nothing is in flight to wait for. Last wins, and the one
        // replaced is named.
        let before = self.model_name();
        let waiting = self.pending_switch.take();
        let mut line = self.enter_door_now(choice, coming_back, asked)?;
        // A switch made with nothing in flight has no moment of the card's to name: it was taken
        // between turns, and that is what is said rather than one of the four invented.
        self.session_registry.note_model_taken(
            &self.cfg.session_id,
            &self.model_name(),
            "between turns",
        );
        if let Some(gone) = waiting {
            let now = self.model_name();
            self.switch_not_carried_out(
                gone.id,
                &format!("replaced by the switch to {now}, made between turns"),
            );
            line.push_str(&format!(
                " The pending switch to {} is replaced by this one.",
                gone.model
            ));
        }
        if self.model_name() != before {
            self.start_warm_up();
        }
        Ok(line)
    }

    /// The one door a pending switch leaves by without being made: called off. Its intent row is
    /// closed, the pending line's segment goes away with the settings publish, and the sentence is
    /// what the caller returns. Two handles come here and only these: the in-flight arm above, where
    /// the model already on was chosen again, and the switch card's cancel option.
    pub(crate) fn call_off_the_pending_switch(&mut self, why: &str) -> Option<String> {
        let gone = self.pending_switch.take()?;
        self.switch_not_carried_out(gone.id, &format!("called off: {why}"));
        let said = format!(
            "the switch to {} is called off - turns stay on {}",
            gone.model,
            self.model_name()
        );
        self.hub.warn("model_switch_pending", said.clone());
        self.publish_settings_quietly();
        Some(said)
    }

    /// The model a child with none named inherits, kept current with `cfg.provider` by every arm of
    /// [`Self::set_provider_now`]: the runner's `base` is a clone from open, and this is the only way
    /// a later move reaches a spawn.
    fn note_the_live_model(&self) {
        *self.live_model.lock().unwrap_or_else(|e| e.into_inner()) = self.cfg.provider.clone();
        // And the parent's pane, which draws this child's model from the `Subagent` event: published
        // once at the spawn only, it named the model the child STARTED on for ever after - after a
        // `/models` typed at the child, after a session-wide choice, after a fallback. This is the
        // one function every arm of a switch calls, so every one of them is covered.
        self.tell_its_parent_the_model();
    }

    /// The twin of `note_the_live_model` at the session's own level: the `harness` view's
    /// `[session model]` disclosure headlines the door the turns go to NOW rather than the
    /// configured precedence, because a config line no `/models` switch moves is the one that
    /// made a seat act on a model it was not on. Called wherever the model moves.
    pub(crate) fn note_the_model_door(&self) {
        *self.model_door.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.provider_line());
        self.refresh_head_answers();
    }

    /// Say this child's model on its PARENT's hub, so the pane that draws the tree re-reads it.
    /// A child and nothing else: a root has no parent to tell. The event carries the model and says
    /// nothing else - an empty field is *not said*, which the head's fold honours - because these
    /// facts (the child's prompt, its state, its answer) are the parent's to publish and not the
    /// child's to guess.
    fn tell_its_parent_the_model(&self) {
        let Some(parent) = self.cfg.parent_session_id.as_deref() else {
            return;
        };
        let Some(hub) = self.session_registry.get(parent) else {
            return;
        };
        hub.publish(letibot_sessionlog::event::SessionEvent::Subagent {
            subagent_id: self.cfg.session_id.clone(),
            state: String::new(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            // The `/models` spelling, which is what the spawn's own event carried.
            model: self.model_name(),
            answer: None,
            slug: String::new(),
        });
    }

    /// Record a switch for the end of this turn and say so: the sentence is both the return value and a
    /// `model_switch_pending` warning, so a head that did not type it has it on the status line. Durable
    /// first (`keep_the_switch`), and a switch it replaces is named.
    pub(crate) fn pend_switch_at(
        &mut self,
        choice: Option<crate::config::ProviderConfig>,
        target: String,
        when: SwitchWhen,
    ) -> String {
        self.pend_switch_at_said(choice, target, when, true, false)
    }

    /// [`Self::pend_switch_at`] with `announce` false when the head has already been told, and
    /// `forced` true for a move nobody chose (`[fallback]`), which keeps the seat refusal.
    pub(crate) fn pend_switch_at_said(
        &mut self,
        choice: Option<crate::config::ProviderConfig>,
        target: String,
        when: SwitchWhen,
        announce: bool,
        forced: bool,
    ) -> String {
        let now = self.model_name();
        // An explicit switch stands over a full door and the answer says the round waits for a
        // seat there; a forced move is refused at its moment, so it promises nothing of the kind.
        let full = if forced {
            None
        } else {
            self.no_seat_for_by_name(&target)
        };
        // The row the switch is, written first, so a daemon that dies before the turn ends leaves it
        // for the next one - and it carries the MOMENT, because a restart must resume both the
        // target and when it stands (`restore_pending_switch`).
        let payload = SwitchPayload::of(&choice, &target, when);
        let put = self.keep_the_switch(&payload);
        let promoted = match self.pending_switch.take() {
            Some(gone) if gone.model == target && gone.when != when => {
                format!(
                    "the switch to {target} is promoted from {} to {}; ",
                    gone.when.word(),
                    when.word()
                )
            }
            _ => String::new(),
        };
        let mut said = format!("{promoted}{}", pending_said_with(&now, &target, when, full));
        if let Some(gone) = put.as_ref().and_then(|p| p.replaced.last()) {
            said.push_str(&format!(
                " It replaces the pending switch to {}.",
                target_of(&gone.payload)
            ));
        }
        self.pending_switch = Some(PendingSwitch {
            id: put.map(|p| p.id),
            choice,
            model: target,
            when,
            forced,
        });
        if announce {
            self.hub.warn("model_switch_pending", said.clone());
        }
        self.publish_settings_quietly();
        said
    }

    /// The switch as a `model_switch` intent, replacing the group's open row: `None` without a store
    /// or when the write was refused, which is said - the switch still waits in memory.
    fn keep_the_switch(&self, payload: &SwitchPayload) -> Option<letibot_tokencore::store::Put> {
        let store = self.store.as_ref()?;
        let json = serde_json::to_string(payload).ok()?;
        let now = letibot_sessionlog::registry::now_ms();
        match store.put_intent(
            &NewIntent {
                session_id: &self.cfg.session_id,
                kind: IntentKind::ModelSwitch,
                coalesce: "model",
                payload: &json,
                from_who: "models",
                issued_ms: now,
            },
            Join::Replace,
            now,
        ) {
            Ok(put) => Some(put),
            Err(why) => {
                self.hub.warn(
                    "model_switch_not_kept",
                    format!(
                        "the switch to {} could not be written to the store ({why}), so a \
                         restart before this turn ends forgets it",
                        payload.target
                    ),
                );
                None
            }
        }
    }

    /// The switch was made: its intent is delivered. A switch with no row (no store) has nothing to mark.
    fn switch_carried_out(&self, id: Option<i64>) {
        let (Some(store), Some(id)) = (self.store.as_ref(), id) else {
            return;
        };
        let _ = store.deliver_intents(&[id], letibot_sessionlog::registry::now_ms());
    }

    /// The switch will not be made - called off, replaced, refused at the apply, or unreadable: the
    /// intent (its own row, or the group's open row when only that is known) is closed with `note`,
    /// so no later turn applies it.
    fn switch_not_carried_out(&self, id: Option<i64>, note: &str) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let now = letibot_sessionlog::registry::now_ms();
        let _ = match id {
            Some(id) => store.close_intents(&[id], note, now).map(|_| ()),
            None => store
                .drop_open_intents(&self.cfg.session_id, IntentKind::ModelSwitch, note, now)
                .map(|_| ()),
        };
    }

    /// A restart brings back a switch that waited for a turn which died with the daemon: the store's
    /// open `model_switch` row, into the field and onto the status line - applied at the next turn's
    /// start (`apply_a_switch_that_waited`), or marked if the session is already on its model.
    pub(crate) fn restore_pending_switch(&mut self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let Some(open) = store
            .open_intents(&self.cfg.session_id, IntentKind::ModelSwitch)
            .ok()
            .and_then(|open| open.last().cloned())
        else {
            return;
        };
        let payload = serde_json::from_str::<SwitchPayload>(&open.payload);
        let Some(payload) = payload.ok() else {
            self.switch_not_carried_out(
                Some(open.id),
                "not applied: the stored switch cannot be read by this build",
            );
            return;
        };
        let when = payload.when;
        let choice = payload.into_choice();
        let target = model_name_of(&choice);
        if target == self.model_name() {
            self.switch_carried_out(Some(open.id));
            return;
        }
        self.pending_switch = Some(PendingSwitch {
            id: Some(open.id),
            choice,
            model: target.clone(),
            when,
            forced: false,
        });
        self.hub.warn(
            "model_switch_pending",
            format!(
                "turns go to {target} {}; {}",
                match when {
                    SwitchWhen::TurnEnd => "from the next turn on".to_string(),
                    SwitchWhen::OnCompaction => {
                        "when this session next compacts".to_string()
                    }
                    other => format!(
                        "{}, when the turn that died would have reached it",
                        other.missed()
                    ),
                },
                match when {
                    // A fold is not a turn: this one waited for a compaction that never came, and it
                    // still does, so the restart neither makes it nor drops it.
                    SwitchWhen::OnCompaction =>
                        "the daemon restarted with the switch still waiting \
                                  for a fold that had not come"
                            .to_string(),
                    _ =>
                        "the daemon restarted with the switch waiting for a turn that died with it"
                            .to_string(),
                }
            ),
        );
    }

    /// The start of a turn is the boundary a restored switch applies at: nothing is in flight, so
    /// there is nothing left to wait for, and this turn runs on the model it names.
    pub(crate) fn apply_a_switch_that_waited(&mut self) {
        if !self.prompt_in_flight.load(Ordering::SeqCst) && self.pending_switch.is_some() {
            self.apply_the_waiting_switch(
                "nothing is in flight, so the switch that waited across the restart stands",
                "for a turn that died with the daemon",
            );
        }
    }

    /// The switch itself, with no question about the turn span: `set_provider` is the door everything asks through and
    /// this is what it calls once nothing is in flight. `end_turn_clock` must not go through that gate, since the span
    /// has just closed and it is applying what the gate recorded.
    fn set_provider_now(
        &mut self,
        choice: Option<crate::config::ProviderConfig>,
        asked: bool,
    ) -> Result<String, HarnessError> {
        self.enter_door_now(choice, false, asked)
    }

    fn enter_door_now(
        &mut self,
        choice: Option<crate::config::ProviderConfig>,
        coming_back: bool,
        asked: bool,
    ) -> Result<String, HarnessError> {
        // A switch clears the measured ratio in both directions: a measurement made on one model is not evidence about
        // another, and carrying it across presents a stale measurement as a current one. The old pair is kept as an
        // estimate that names its model, and the clear sits inside each arm so a refusal still changes nothing.
        match choice {
            // The daemon's own server takes token ids, and a byte-vocabulary session has none it could read: refused
            // before anything changes. The guard reads the vocabulary the engine tokenizes with NOW, which a
            // cross-weights switch may have replaced since the daemon started.
            None if self.engine.vocab().is_bytes() => {
                Err(HarnessError::Setup(NO_VOCAB_FOR_LOCAL.to_string()))
            }
            // `/models local` is a RETURN to the daemon's own weights, address, sampling, marker,
            // window and vocabulary, re-seated, not a provider clear. `set_own_server` is this arm.
            None => self.set_own_server(true),
            Some(pc) => {
                // A door whose SERVER says every seat is working is not moved onto by a move
                // nobody chose: refused with the numbers, since "full" without them cannot be told
                // apart from a door that was never reachable, and the count is the server's own so
                // it holds the sessions other hosts are driving there. An EXPLICIT switch always
                // applies (the operator's ruling, 2027-01-02), and its answer says the round waits
                // for a seat there. A session coming back is not a move: its round waits for a
                // seat there, as it did before the daemon ended.
                let full = if coming_back {
                    None
                } else {
                    self.no_seat_for(&pc)
                };
                if !asked && let Some((busy, capacity)) = full {
                    let target = model_name_of(&Some(pc.clone()));
                    self.hub.warn(
                        "model_seat_full",
                        super::seats::seat_full_warn(&target, busy, capacity),
                    );
                    return Err(HarnessError::Setup(super::seats::seat_full_said(
                        &target, busy, capacity,
                    )));
                }
                // A door whose window cannot hold the conversation is moved onto by folding to fit
                // it first. A fold that lands nowhere leaves the session where it is.
                let refused = self.refused_door.take();
                let folded = match self.too_small_for_it(&pc) {
                    Some((resident, window)) => {
                        self.fold_for_the_move(&pc, resident, window, refused.as_deref())?
                    }
                    None => String::new(),
                };
                let p = self.built_door(&pc)?;
                // Not "METERED": a remote door's caps are a cache fact (the prefix check is
                // skipped), and two seats read the old word as a bill.
                let tail = if pc.self_hosted(self.cfg.providers_file.as_deref()) {
                    "SELF-HOSTED; the prefix check is skipped, the ledger stays the record"
                } else {
                    "remote API: the prefix check is skipped; the ledger stays the record"
                };
                let mut line = format!(
                    "{folded}turns go to {}/{} from the next one on — {tail}",
                    p.name(),
                    p.model()
                );
                // What the move costs, when it costs a whole prefill. The claim is about THIS
                // daemon's own record - a prefix cache belongs to a door, and a door this session has
                // never been sent to holds no copy of these bytes - so it is read here, before the
                // switch, from `doors_sent` and the prompt the last round measured. A door that has
                // carried this session says nothing: it may still hold the prefix and it may have
                // dropped it, and neither is ours to assert.
                let door = p.authority();
                let model = format!("{}/{}", p.name(), p.model());
                if !self.doors_sent.contains(&door)
                    && let Some(tokens) = self.measured_prompt()
                {
                    line.push(' ');
                    line.push_str(&cold_prefill_said(&model, &door, tokens));
                }
                // The window follows the model: compaction is planned against `context_window`, and
                // it came from the LOCAL server's `/props`, so leaving it there measured a cloud
                // conversation against the llama-server's window.
                line.push_str(&self.retune_window(&pc));
                if let Some((busy, capacity)) = full {
                    line.push_str(&format!(
                        "; {}",
                        super::seats::seat_wait_clause(busy, capacity)
                    ));
                }
                // After everything that can fail, and before anything reads it.
                self.note_the_way_back();
                self.carry_the_scale();
                self.cfg.ledger_scale = None;
                // The same session's marks and the same write: a model switched to mid-conversation
                // learns for this session and no other.
                self.provider = Some(scoped_provider(
                    p,
                    self.picture_marks.clone(),
                    Some(persist_marks(
                        self.cfg.store_at(),
                        self.cfg.session_id.clone(),
                    )),
                ));
                self.cfg.provider = Some(pc);
                // A door now answers, so the named entry this session may have been on is behind
                // it: `Config::fleet_model` is about a `provider: None` session.
                self.cfg.fleet_model = None;
                // And the children's copy of the fact: a child with no model named reads the
                // slot, not `base`, so it follows this move - a fallback's off a dead account most
                // of all.
                self.note_the_live_model();
                // Say it, or the head goes on drawing the old name: the header reads the model
                // from the daemon's word, and that word was sent once at attach.
                self.publish_settings();
                // And the harness view's `[session model]` line names THIS, not the config.
                self.note_the_model_door();
                Ok(line)
            }
        }
    }

    /// Keep the ratio a switch is about to clear, named after the model that measured it. Called only where the switch
    /// SUCCEEDED, since one refused for a missing key changes nothing. A second switch with nothing measured between
    /// keeps the older pair rather than overwriting it with `None`.
    pub(super) fn carry_the_scale(&mut self) {
        let Some((ledger, provider)) = self.cfg.ledger_scale else {
            return;
        };
        // The model being LEFT, in `/models`' spelling (`deepseek/deepseek-flash`), read
        // before the caller overwrites anything.
        let model = self.model_name();
        self.cfg.carried_scale = Some(crate::config::CarriedScale {
            model,
            ledger,
            provider,
        });
    }

    /// Remember the model this switch is leaving, so a refusal can name the way back.
    ///
    /// Read BEFORE anything moves, and only where the move cannot fail after it.
    fn note_the_way_back(&mut self) {
        self.switch_back = Some(SwitchBack {
            previous: self.model_name(),
        });
    }

    /// A switch that fails says how to go back, or `None` when this is not that. Without it the operator has to
    /// remember what the session had been on, while the daemon knew the name and the command. 4xx only, and the armed
    /// state is TAKEN, so repeating the advice every turn cannot make it furniture.
    pub fn switch_back_notice(&mut self, e: &HarnessError) -> Option<String> {
        let back = self.switch_back.take()?;
        let code = provider_refusal(e)?;
        let now = self.model_name();
        if now == back.previous {
            // The round went to the model this session already was on - a switch that
            // landed on the name in force is not a switch, and there is nowhere back.
            return None;
        }
        Some(switch_back_said(&back.previous, &now, code))
    }

    /// Hold the turn about to run to a command file's `allowed-tools`; `None` lifts it.
    pub fn set_turn_tools(&mut self, rules: Option<crate::commands::ToolRules>) {
        self.turn_tools = rules;
    }

    /// Put a command file's `model` on for the turn it starts, without writing the session row.
    /// `Ok(None)` is that model already answering; `Ok(Some(back))` is what
    /// [`Harness::end_turn_model`] restores. A fleet model is refused: it re-renders the conversation.
    pub fn turn_model(&mut self, spec: &str) -> Result<Option<TurnModelBack>, String> {
        if self.prompt_in_flight.load(Ordering::SeqCst) {
            return Err("a turn is already running on this session".into());
        }
        if self.on_foreign_weights() {
            return Err(format!(
                "this session is on a fleet model, and `{spec}` for one turn would re-seat \
                 the conversation twice"
            ));
        }
        let (provider, model) = crate::slash::split_model_name(spec);
        let (choice, _) = crate::slash::models_choice(
            &provider,
            model.as_deref(),
            None,
            self.cfg.providers_file.as_deref(),
        )
        .map_err(|lines| lines.join("; "))?;
        let target = match choice {
            crate::slash::ModelChoice::OwnServer => None,
            crate::slash::ModelChoice::Metered(pc) => Some(pc),
            crate::slash::ModelChoice::Local(m) => {
                return Err(format!(
                    "`{}` is a fleet model, and switching to it re-seats the conversation",
                    m.name
                ));
            }
        };
        if model_name_of(&target) == self.model_name() {
            return Ok(None);
        }
        let back = TurnModelBack {
            provider: self.cfg.provider.clone(),
        };
        self.set_provider_now(target, false)
            .map_err(|e| e.to_string())?;
        Ok(Some(back))
    }

    /// The model the session was on before [`Harness::turn_model`], put back.
    pub fn end_turn_model(&mut self, back: TurnModelBack) -> Result<(), String> {
        if model_name_of(&back.provider) == self.model_name() {
            return Ok(());
        }
        self.set_provider_now(back.provider, false)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// The whole of `/models NAME`, in one place for both callers: the worker's arm and the retry loop's poll. Two
    /// copies would be two places for the screen, the row and the answer to disagree. Asked for in flight it is recorded
    /// and not applied, and the reply still says when it takes. The choice is resolved by the caller.
    pub fn apply_model_choice(
        &mut self,
        choice: crate::slash::ModelChoice,
        mut lines: Vec<String>,
    ) -> crate::slash::SlashReply {
        // What answers before, so the row is written only when it moved: a pending switch leaves
        // this name alone, and a row written with the other model's name would make a restart resume
        // on a model this daemon never ran.
        let was = self.model_name();
        // The name the pick is for, read before the switch consumes the choice: in flight it waits
        // for the turn's end, so what answers now is not yet it.
        let picked = match &choice {
            crate::slash::ModelChoice::OwnServer => "local".to_string(),
            crate::slash::ModelChoice::Metered(pc) => model_name_of(&Some(pc.clone())),
            crate::slash::ModelChoice::Local(m) => m.name.clone(),
        };
        let applied = match choice {
            crate::slash::ModelChoice::OwnServer => self.set_provider(None),
            crate::slash::ModelChoice::Metered(pc) => self.set_provider(Some(pc)),
            // Its own door, because it verifies the vocabulary before it moves
            // anything - see `Harness::set_local_model`.
            crate::slash::ModelChoice::Local(m) => self.set_local_model(&m),
        };
        match applied {
            Ok(line) => {
                // The choice goes to the session row in the same breath: a switch that reached the
                // screen but not the row was a choice that expired with the process. A pending one
                // is written where it is applied instead.
                if self.model_name() != was
                    && let Err(why) = self.persist_provider_choice()
                {
                    lines.push(why);
                }
                lines.push(line);
                // A pick that took stands over a limit's way back: the lift keeps it.
                self.note_a_pick(&picked);
                crate::slash::SlashReply { lines, ok: true }
            }
            Err(e) => {
                lines.push(e.to_string());
                crate::slash::SlashReply { lines, ok: false }
            }
        }
    }

    /// What this session's SUBAGENTS run on, as it stands in the slot every spawn reads: the
    /// `/models` spelling (`name/model`, `local`, a fleet entry's name), or `None` for *the tree's
    /// `[subagents] model` decides*, which is what a session that never chose gets.
    pub fn subagents_model(&self) -> Option<String> {
        self.subagent_choice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// What a spawn would run on with nothing named, for the line that says where a session's
    /// subagents go when nobody chose: the file's `subagent_model` read NOW - this is where the
    /// operator checks what the next child lands on - or *the parent's own model* when none is named.
    pub(crate) fn tree_subagent_choice(&self) -> String {
        match crate::harness::children::leticode_now(&self.cfg) {
            Ok(read) => {
                for w in &read.warnings {
                    self.hub.warn("config_fallback", w.clone());
                }
                read.config.subagent_model
            }
            Err(_) => None,
        }
        .map(|m| format!("the file's `subagent_model`, `{m}`"))
        .unwrap_or_else(|| "their parent's own model (no `subagent_model` in the file)".to_string())
    }

    /// The one line `/models` prints about this scope, and the value the head's settings row
    /// carries: what this session's subagents run on, and whose choice that is.
    pub fn subagents_model_line(&self) -> String {
        match self.subagents_model() {
            Some(m) => format!("subagents: {m} — this session's choice"),
            None => format!("subagents: inherit — {}", self.tree_subagent_choice()),
        }
    }

    /// The answer to a bare `/models`: what answers this conversation, the providers, and what this
    /// session's subagents run on. One function for the daemon's own verb and a subagent's, so a
    /// child's listing cannot say a different set of facts from its parent's.
    pub fn models_listing_reply(&self) -> crate::slash::SlashReply {
        let mut lines = crate::slash::models_listing(&self.provider_line());
        lines.push(self.subagents_model_line());
        crate::slash::SlashReply { lines, ok: true }
    }

    /// The whole ACT of one parsed `/models …` line, scope and all - the one door every caller of a
    /// typed line goes through (`Sessions::slash` between turns, a running turn's queue, and a
    /// subagent's own thread). The line is resolved once, here, so a scope cannot be read one way by
    /// the door that answers it and another by the door that forwards it.
    pub(crate) fn apply_models_line(
        &mut self,
        provider: &str,
        model: Option<&str>,
        key: Option<&str>,
        subagents: bool,
        when: Option<SwitchWhen>,
        max_turns: Option<crate::slash::TurnCap>,
    ) -> crate::slash::SlashReply {
        let mut lines = Vec::new();
        // Claude Code is an engine, not a door: the switch moves who runs the turns, and for
        // subagents the word is kept as it is, since the provider resolver reads `claude` as the API.
        let word = match model {
            Some(m) => format!("{provider}/{m}"),
            None => provider.to_string(),
        };
        if let Some(why) = crate::claude_engine::Choice::refusal(&word) {
            lines.push(why);
            return crate::slash::SlashReply { lines, ok: false };
        }
        // Codex is an engine too: the word names it before any door does.
        if let Some(choice) = crate::codex_engine::Choice::parse(&word) {
            if subagents {
                lines.push(
                    "Codex runs this session's turns; the subagents' door is left as it is".into(),
                );
                return crate::slash::SlashReply { lines, ok: false };
            }
            return self.run_on_codex(choice, lines);
        }
        let named = crate::claude_engine::Choice::parse(&word);
        if let Some(choice) = named {
            if subagents {
                return self.apply_subagents_model_choice(Some(choice.name()), when, lines);
            }
            return self.run_on_claude(choice, max_turns, lines);
        }
        if !subagents && self.cfg.engine == crate::claude_engine::Engine::Claude {
            self.cfg.engine = crate::claude_engine::Engine::Letibot;
            self.claude_window = None;
            if let Some(store) = &self.store {
                let _ = store.set_window(&self.cfg.session_id, self.cfg.context_window);
            }
            crate::harness::claude_turn::release(&self.cfg.session_id);
            lines.push(
                "turns leave Claude Code: its process is closed, and this conversation's \
                 rows stay"
                    .into(),
            );
        }
        if !subagents && self.cfg.engine == crate::claude_engine::Engine::Codex {
            self.cfg.engine = crate::claude_engine::Engine::Letibot;
            self.codex_window = None;
            if let Some(store) = &self.store {
                let _ = store.set_window(&self.cfg.session_id, self.cfg.context_window);
            }
            crate::harness::codex_turn::release(&self.cfg.session_id);
            lines.push(
                "turns leave Codex: its app-server is closed, and this conversation's rows stay"
                    .into(),
            );
        }
        // The session's OWN providers file, the one its provider is built from: a door resolved
        // out of the box default is one this session may not be able to run, and reading the box
        // default at all makes the act answer differently depending on what the machine holds.
        // Every other read here (`registry::lookup`, `build_provider`, the listing) takes this.
        match crate::slash::models_request(
            provider,
            model,
            key,
            subagents,
            self.cfg.providers_file.as_deref(),
        ) {
            Ok(crate::slash::ModelsRequest::Conversation(choice, more)) => {
                lines.extend(more);
                // A fold is not a turn, so a switch waiting for one cannot be MADE here even
                // between turns - the door below would move the session now and the moment named
                // would be lost. Every other moment means "now" to a door with no call in flight,
                // which is what `apply_model_choice` is.
                if when == Some(SwitchWhen::OnCompaction) {
                    let (pc, target) = match *choice {
                        crate::slash::ModelChoice::Metered(ref pc) => {
                            (Some(pc.clone()), model_name_of(&Some(pc.clone())))
                        }
                        crate::slash::ModelChoice::OwnServer => (None, "local".to_string()),
                        // A fleet entry is switched by its own door, which RE-SEATS the
                        // conversation, and a pending switch carries a metered config and nothing
                        // else. So the moment cannot be kept for it, and that is said rather than
                        // quietly answered with a different one.
                        crate::slash::ModelChoice::Local(ref m) => {
                            lines.push(format!(
                                "`{}` is a fleet model: a switch to it re-seats the conversation, \
                                 which a switch waiting for a fold cannot carry, so nothing moved - a \
                                 plain `/models {}` between turns does",
                                m.name, m.name
                            ));
                            return crate::slash::SlashReply { lines, ok: false };
                        }
                    };
                    let said = self.pend_switch_at(pc, target, SwitchWhen::OnCompaction);
                    lines.push(said);
                    return crate::slash::SlashReply { lines, ok: true };
                }
                self.apply_model_choice(*choice, lines)
            }
            Ok(crate::slash::ModelsRequest::Subagents {
                target,
                notes: more,
            }) => {
                lines.extend(more);
                self.apply_subagents_model_choice(target, when, lines)
            }
            Err(mut why) => {
                why.extend(lines);
                crate::slash::SlashReply {
                    lines: why,
                    ok: false,
                }
            }
        }
    }

    /// [`Harness::apply_models_line`] for a line as it was typed or queued, which is what a subagent's
    /// own thread holds: the parse and the act in one.
    ///
    /// The MOMENT the caller named rides through here, the same one the daemon's slash door keeps
    /// (`Sessions::slash`): a fold has not come, so `on-compaction` still means later. Throwing it
    /// away made a parent's `task_model NAME on-compaction` reach a parked child as an immediate
    /// switch, and the model that was supposed to write the next summary had already gone.
    pub(crate) fn apply_a_models_line(&mut self, line: &str) -> crate::slash::SlashReply {
        match crate::slash::Slash::parse(line) {
            crate::slash::Slash::Models => self.models_listing_reply(),
            crate::slash::Slash::ModelsSet {
                provider,
                model,
                key,
                when,
                subagents,
                max_turns,
            } => {
                // Of the moments, only the fold's survives a door with no call in flight, and for
                // the same reason the daemon's door gives: every other one is the next call, which
                // is what this door does. Narrowed here rather than passed whole so a `--subagents`
                // line forwarded to this child's own children spells its moments exactly as a root's
                // would.
                let moment = match SwitchWhen::of_line(when) {
                    Some(SwitchWhen::OnCompaction) => Some(SwitchWhen::OnCompaction),
                    _ => None,
                };
                self.apply_models_line(
                    &provider,
                    model.as_deref(),
                    key.as_deref(),
                    subagents,
                    moment,
                    max_turns,
                )
            }
            other => crate::slash::SlashReply {
                lines: vec![format!(
                    "/{line}: {other:?} is not a model verb this session answers"
                )],
                ok: false,
            },
        }
    }

    /// `/models NAME --subagents`: what this session's CHILDREN run on. The choice is recorded on this
    /// session's row and in the slot every spawn reads - so a child spawned later STARTS on it - and
    /// the running children are told the line, each taking it at its own boundary. `None` is
    /// `inherit`: the tree's `[subagents] model` decides again for the children this session spawns
    /// FROM NOW ON, and the running ones are left where the choice put them - there is no word to send
    /// them, since which model a child would have inherited is its own role's answer and not this
    /// session's to guess. This session's own turns never move either way.
    pub(crate) fn apply_subagents_model_choice(
        &mut self,
        target: Option<String>,
        when: Option<SwitchWhen>,
        mut lines: Vec<String>,
    ) -> crate::slash::SlashReply {
        // The durable half first: a choice the row refused is a choice a restart would lose, so it is
        // not made at all rather than made until the process ends.
        if let Some(store) = &self.store
            && let Err(e) = store.set_subagent_model(&self.cfg.session_id, target.as_deref())
        {
            lines.push(format!(
                "this session's subagents were not moved: the choice could not be written to the \
                 session row ({e})"
            ));
            return crate::slash::SlashReply { lines, ok: false };
        }
        *self
            .subagent_choice
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = target.clone();
        let Some(m) = target else {
            // `inherit` tells the running children nothing, and says so: `models inherit` at a
            // child would be a switch to a provider of that name, which no box has.
            lines.push(format!(
                "this session's subagents go back to {} for the children it spawns from now on, \
                 and the choice this session made is gone. The running ones stay on the model they \
                 were moved to: `/models NAME` at a child moves that one now",
                self.tree_subagent_choice()
            ));
            self.publish_settings_quietly();
            return crate::slash::SlashReply { lines, ok: true };
        };
        // And the running ones, through their own queues: each answers the line as itself, at
        // whatever boundary it is at, which is what makes one moment per child rather than one
        // moment imposed on them all.
        let (told, nothing) = self.tell_the_children(&m, when);
        lines.push(format!(
            "this session's subagents run on {m} from now on; children it spawns later start there, \
             and {} — a spawn's own `model:` still wins",
            told_line(told, &nothing)
        ));
        self.publish_settings_quietly();
        crate::slash::SlashReply { lines, ok: true }
    }

    /// The running children told about a switch, and the ones that could not be: the handles this
    /// session's tree has not finished with, whose hub is still this daemon's. `when` rides into the
    /// line as the moment's word, so a child that is mid-turn answers it through its own card schedule.
    fn tell_the_children(&self, target: &str, when: Option<SwitchWhen>) -> (usize, Vec<String>) {
        let line = match when.map(|w| w.word()) {
            Some(w) if !w.is_empty() => format!("models {target} {w}"),
            _ => format!("models {target}"),
        };
        let me = format!("agent:{}", self.cfg.session_id);
        let mut told = 0;
        let mut nothing = Vec::new();
        for (handle, slot) in self
            .tree_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            if slot.has_exited() {
                continue;
            }
            match self.session_registry.get(handle) {
                Some(hub)
                    if hub.submit_daemon(
                        me.clone(),
                        "subagents-model",
                        letibot_sessionlog::CommandKind::Slash { line: line.clone() },
                    ) =>
                {
                    told += 1
                }
                Some(_) => nothing.push(format!("{handle} (its queue is closed)")),
                None => nothing.push(format!("{handle} (no session yet)")),
            }
        }
        (told, nothing)
    }

    /// `/effort`: this session's level on the one scale. A cloud door is rebuilt with it, the
    /// measured scale kept, since the model is the same. A local dialect renders effort into the
    /// prefix, so there it is refused rather than forking the conversation.
    pub fn set_effort(&mut self, want: Option<&str>) -> crate::slash::SlashReply {
        if self.cfg.engine == crate::claude_engine::Engine::Claude {
            return self.set_claude_effort(want);
        }
        if self.cfg.engine == crate::claude_engine::Engine::Codex {
            return crate::slash::SlashReply {
                lines: vec![
                    "/effort: Codex sets its own reasoning effort; letibot has no knob for it"
                        .into(),
                ],
                ok: false,
            };
        }
        let now = self.cfg.effort.clone().unwrap_or_else(|| "default".into());
        let Some(want) = want else {
            return crate::slash::SlashReply {
                lines: vec![format!(
                    "effort {now}; the scale is {}",
                    letibot_provider::effort::WORDS
                )],
                ok: true,
            };
        };
        let refuse = |line: String| crate::slash::SlashReply {
            lines: vec![line],
            ok: false,
        };
        let word = match crate::cli::effort_flag(want) {
            Ok(w) => w,
            Err(why) => return refuse(format!("/{why}")),
        };
        let Some(pc) = self.cfg.provider.clone() else {
            return refuse(format!(
                "effort is rendered into the local model's prompt, so it is set when a session \
                 starts: --effort {word}"
            ));
        };
        if self.prompt_in_flight.load(Ordering::SeqCst) {
            return refuse("a turn is running; /effort again when it ends".into());
        }
        let p = match build_provider(
            &pc,
            self.cfg.providers_file.as_deref(),
            provider_notes(&self.hub),
            self.cfg.deadlines_for(Some(&pc)),
            Some(&word),
            Some(crate::harness::open::provider_refusals(&self.cfg)),
            self.cfg.image_budget_for(Some(&pc)),
            Some(self.cfg.session_id.as_str()),
            Some("agent"),
            self.waiting(),
            crate::harness::open::delta_turns(&self.cfg),
        ) {
            Ok(p) => p,
            Err(why) => return refuse(why),
        };
        self.provider = Some(scoped_provider(
            p,
            self.picture_marks.clone(),
            Some(persist_marks(
                self.cfg.store_at(),
                self.cfg.session_id.clone(),
            )),
        ));
        self.cfg.effort = Some(word.clone());
        self.publish_settings();
        crate::slash::SlashReply {
            lines: vec![format!("effort {now} -> {word} from the next turn")],
            ok: true,
        }
    }

    /// Back to the daemon's own server: the `None` arm of `set_provider`. `reseat_foreign` is the wrinkle, since
    /// `/models local` means the daemon's server as it was started, while a switch between two fleet models calls this
    /// only to get off a metered provider first and passes `false` to skip a re-seat it would throw away.
    fn set_own_server(&mut self, reseat_foreign: bool) -> Result<String, HarnessError> {
        self.note_the_way_back();
        self.provider = None;
        self.cfg.ledger_scale = None;
        // The carried pair goes too: coming home means the ledger IS the prompt again, so a ratio
        // measured by a cloud model would convert a count that needs no conversion.
        self.cfg.carried_scale = None;
        self.cfg.provider = None;
        // `/models local` is the daemon's OWN server, which is the one door whose fold keeps the
        // larger tail: whatever named entry this session was on is left behind.
        self.cfg.fleet_model = None;
        self.note_the_live_model();
        // The return itself: every field a fleet switch overwrote, given back the value the daemon
        // started with. Half a return is a line that names the wrong box, which is the provenance
        // defect in report form.
        let own = self.own_server.clone();
        let mut reseat = String::new();
        let foreign = self.on_foreign_weights();
        if foreign && reseat_foreign {
            // The mirror of the switch's cross-weights arm, aimed home: the daemon's own pair, the conversation
            // re-rendered under it, a fork keyed by the daemon's own template sha. What moved is read BEFORE the
            // re-seat, because the re-seat overwrites it.
            let (was_vocab, was_dialect) =
                (self.engine.vocab().source().to_string(), self.cfg.dialect);
            self.reseat_to_own(&own)?;
            reseat = format!(
                ". Weights back — `{}` → `{}`, dialect {} → {} — and the conversation \
                 was re-rendered for them again: one more cold prefill, one more fork",
                was_vocab,
                own.vocab.source(),
                was_dialect.name(),
                own.dialect.name()
            );
        } else if foreign {
            // Off a metered provider on the way to another fleet model's weights:
            // everything the cross-weights switch is about to overwrite is left
            // exactly as it is, and the fork that would waste a prefill is not run.
        } else {
            self.cfg.endpoint = own.endpoint.clone();
            self.cfg.model = own.model.clone();
            self.engine.endpoint = own.endpoint.clone();
            self.engine.model = own.model.clone();
            if self.cfg.media_marker != own.media_marker {
                self.cfg.media_marker = own.media_marker.clone();
                self.engine.media_marker = own.media_marker;
            }
            // A fleet switch may have replaced the sampling; the daemon's own
            // server gets the sampling it started with back.
            self.cfg.sampling = own.sampling.clone();
            self.engine.sampling = own.sampling;
        }
        // Back to the server's own window, the one its `/props` reported at startup. Restored
        // rather than recomputed: the local endpoint is not asked again here, and keeping a cloud
        // model's window over a local conversation is the same bug pointing the other way.
        let mut line = format!(
            "turns go to the local server at {} ({}) from the next one on",
            self.cfg.endpoint.authority(),
            self.cfg.model
        );
        if let Some(w) = self.local_window.take() {
            if w != self.cfg.context_window {
                line.push_str(&match w {
                    Some(w) => format!(". Context window back to {w}"),
                    None => ". The local server never reported a window".into(),
                });
            }
            self.cfg.context_window = w;
        }
        line.push_str(&reseat);
        self.publish_settings();
        // The return re-seats the session on its own server, so the door moves with it.
        self.note_the_model_door();
        Ok(line)
    }

    /// Is this session on weights that are not the daemon's own? The one question that decides whether a return to the
    /// daemon's own server is an address move or a re-seat. Named because two readers ask different questions of it:
    /// whether to fork, and whether a RUNNING TURN may carry a `/models local` out itself.
    pub(crate) fn on_foreign_weights(&self) -> bool {
        self.cfg.vocab_gguf != self.own_server.vocab_gguf
            || self.cfg.dialect != self.own_server.dialect
    }

    /// The re-seat half of a return to the daemon's own weights: the mirror of `set_local_model_weights`, aimed at the
    /// `OwnServer` pair. The facts come from the record rather than a probe: the engine is rebuilt from the daemon's own
    /// vocabulary and wiring, the fork's prefix row is keyed by its template sha, and the conversation is re-rendered.
    fn reseat_to_own(&mut self, own: &OwnServer) -> Result<(), HarnessError> {
        if self.store.is_none() {
            return Err(HarnessError::Setup(
                "coming back to this daemon's own weights re-renders the conversation \
                 into a fork, and a fork needs a store to write it to; this session \
                 has none, so it stays on the weights it is on"
                    .into(),
            ));
        }
        let mut engine = TurnEngine::new(
            own.vocab.clone(),
            own.wiring.renderer.clone(),
            own.wiring.parser.clone(),
            own.endpoint.clone(),
            letibot_backend::BackendCaps::OWN_SERVER,
            own.model.clone(),
            own.sampling.clone(),
        )
        // The way back is the same conversation too: the id is the session's, not the endpoint's.
        .map(|e| e.with_session(&self.cfg.session_id))
        .map_err(|e| {
            HarnessError::Setup(format!(
                "the {} dialect does not fit the vocabulary at `{}`: {e} — the pair \
                 this daemon STARTED with, which cannot have drifted. This is a bug, \
                 not a configuration: the same pair opened this session.",
                own.dialect.name(),
                own.vocab.source()
            ))
        })?;
        engine.media_marker = own.media_marker.clone();
        // The notes are re-read here for the same reason as the other direction: this fork re-renders
        // message 0, so a notes change rides it rather than asking for a re-seat of its own.
        let next = StablePrefix {
            system: self.system_with_live_notes_measured(engine.vocab()),
            tools_json: crate::harness::open::head_tools_json(
                &own.wiring,
                &self.runtime.registry,
                crate::harness::open::room_shape(&self.cfg),
            ),
        };
        let measured = engine
            .open(&format!("{}#return-probe", self.cfg.session_id), &next)
            .map_err(|e| HarnessError::Setup(format!("rendering the home prompt: {e}")))?;
        let rec = StablePrefixRecord {
            dialect_sha: hex32(&own.wiring.spec().template_sha),
            system: next.system.clone(),
            tools_json: next.tools_json.clone(),
            tokens: measured.ledger.prefix_tokens().to_vec(),
            h_init: measured.ledger.h_init(),
            vocab_source: own.vocab.source().to_string(),
            effort: self.cfg.effort.clone(),
        };
        drop(measured);
        let next_id = self
            .store
            .as_ref()
            .expect("refused above")
            .put_stable_prefix(&rec)
            .map_err(|e| HarnessError::Store(e.to_string()))?;

        self.engine = engine;
        // The same assignment as the switch's, in the other direction: the session is back on
        // the vocabulary it opened on and the notes source measures with what the section
        // will. See `Harness::install_notes_source`.
        self.note_vocab = own.vocab.clone();
        self.render = own.wiring.clone();
        self.cfg.dialect = own.dialect;
        self.cfg.vocab_gguf = own.vocab_gguf.clone();
        self.cfg.endpoint = own.endpoint.clone();
        self.cfg.model = own.model.clone();
        self.cfg.sampling = own.sampling.clone();
        self.cfg.media_marker = own.media_marker.clone();

        let items = self.session.items.clone();
        let outcome = CompactionOutcome {
            turn_id: format!("{}#home", self.transcript_id),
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
        self.say_rerendering(items.len(), false);
        let forked = self.fork_to_summary(
            &outcome,
            Some(&next),
            Some(&next_id),
            ForkTail {
                items: &items,
                split: None,
                because: "",
            },
        );
        self.compacting = false;
        self.say_rerendering(items.len(), true);
        // The engine moved first, so a fork failure here would leave the session rendering the own dialect over a
        // foreign-rendered ledger, the corruption this file refuses. The fork cannot fail halfway, so this names the
        // state rather than papering over it.
        forked.map_err(|e| {
            HarnessError::Setup(format!(
                "re-rendering the conversation for this daemon's own weights: {e}. \
                 The switch to them did not complete; stay on the weights the \
                 conversation is rendered for and re-try the switch"
            ))
        })?;
        self.adopt_reseat(Some((next, next_id)));
        Ok(())
    }

    /// Why the door `pc` cannot hold this conversation as it stands: the resident count and the
    /// target's window (catalogue, else the door's `window =`), which a move folds to fit first. A
    /// door with no named window is left alone, and so is the model already on.
    pub(crate) fn too_small_for_it(
        &mut self,
        pc: &crate::config::ProviderConfig,
    ) -> Option<(u64, u64)> {
        if model_name_of(&Some(pc.clone())) == self.model_name() {
            return None;
        }
        let preset =
            letibot_provider::registry::lookup(&pc.name, self.cfg.providers_file.as_deref())
                .ok()?;
        let window = preset.window(
            pc.model.as_deref(),
            &letibot_provider::catalogue::Catalogue::load(),
        )?;
        let resident = self.measure_resident().tokens;
        (resident + crate::config::headroom_of(window) > window).then_some((resident, window))
    }

    /// The same question in the form a `[fallback]` list spells it: a `/models` name, no door yet.
    pub(crate) fn too_small_for_it_by_name(&mut self, name: &str) -> Option<(u64, u64)> {
        let (provider, model) = crate::slash::split_model_name(name);
        self.too_small_for_it(&crate::config::ProviderConfig {
            name: provider,
            model,
            ..Default::default()
        })
    }

    /// Point `context_window` at the model that will answer, and say what moved: the sentence to append to the
    /// switch's report, empty when nothing changed. An unknown model leaves the window alone AND says so, since the
    /// silent half of this bug was that nobody could tell which window was in force.
    fn retune_window(&mut self, pc: &crate::config::ProviderConfig) -> String {
        // Remembered on the way out to the first provider, so `/models local`
        // restores the server's own number rather than keeping a cloud model's.
        if self.local_window.is_none() {
            self.local_window = Some(self.cfg.context_window);
            // And mirrored to the runner, which needs it for a `local` child spawned while THIS
            // session is on a provider. One write site, so the two cannot disagree.
            if let Ok(mut g) = self.local_window_cell.lock() {
                *g = self.local_window;
            }
        }
        let Ok(preset) =
            letibot_provider::registry::lookup(&pc.name, self.cfg.providers_file.as_deref())
        else {
            return String::new();
        };
        let cat = letibot_provider::catalogue::Catalogue::load();
        let was = self.cfg.context_window;
        match preset.window(pc.model.as_deref(), &cat) {
            Some(w) if Some(w) == was => String::new(),
            Some(w) => {
                self.cfg.context_window = Some(w);
                // `window_moved` converts, because a metered model counts with the provider's
                // units and the ledger's count over-counts by the rows it is never sent.
                window_moved(&self.cfg, was, w, self.session.prompt_len() as u64)
            }
            None => format!(
                ". The catalogue has no window for {}/{}, so compaction still plans \
                 against {} — check that is the right size before a long turn",
                pc.name,
                pc.model.clone().unwrap_or_else(|| {
                    letibot_provider::name::default_model(
                        preset,
                        self.cfg.providers_file.as_deref(),
                        &cat,
                    )
                }),
                match was {
                    Some(w) => w.to_string(),
                    None => "no window at all".into(),
                }
            ),
        }
    }

    /// What answers this session's turns right now, for `/models`.
    pub fn provider_line(&self) -> String {
        match &self.provider {
            None => format!(
                "local — {} at {}",
                self.cfg.model,
                self.cfg.endpoint.authority()
            ),
            Some(p) => format!("{}/{} (metered)", p.name(), p.model()),
        }
    }

    /// This session's model, spelled the way `/models` takes it: `local`, `name`, or `name/model`. Two readers ask
    /// which model the session is on rather than what answers it: the session row a restart reads back, and the retry
    /// loop's fallback. `provider_line` is the other question, the one a person reads, and they are not merged.
    pub fn model_name(&self) -> String {
        if self.cfg.engine == crate::claude_engine::Engine::Claude {
            return self.cfg.claude.name();
        }
        if self.cfg.engine == crate::claude_engine::Engine::Codex {
            return self.cfg.codex.name();
        }
        match &self.cfg.provider {
            None => "local".to_string(),
            Some(pc) => match &pc.model {
                Some(m) => format!("{}/{m}", pc.name),
                None => pc.name.clone(),
            },
        }
    }

    /// The models this box's sessions were last switched to, newest first, at most
    /// [`RECENT_MODELS`]. The stored row is a session's latest choice and can be a bare preset, so
    /// each is resolved to a switch name here rather than by every head.
    pub fn recent_models(&self) -> Vec<String> {
        let Some(store) = &self.store else {
            return Vec::new();
        };
        // A few more than the card draws: the current model is dropped below, and two sessions on
        // one model collapse to one line.
        let Ok(stored) = store.recent_models(RECENT_MODELS + 3) else {
            return Vec::new();
        };
        let now = self.model_name();
        let now = letibot_sessionlog::protocol::model_word(&now);
        let mut out: Vec<String> = Vec::new();
        // Read once, and only if a stored choice is a bare preset: most boxes store `preset/model`.
        let mut catalogue: Option<std::sync::Arc<letibot_provider::catalogue::Catalogue>> = None;
        for choice in stored {
            let choice = letibot_sessionlog::protocol::model_word(&choice).to_string();
            let name = match choice.split_once('/') {
                Some((_, model)) if !model.is_empty() => choice.clone(),
                // `preset/` names no model; the card would draw a switch the daemon refuses.
                Some(_) => continue,
                None if choice == "local" || choice == "claude" => choice.clone(),
                None => match letibot_provider::registry::lookup(
                    &choice,
                    self.cfg.providers_file.as_deref(),
                ) {
                    Ok(p) => {
                        let cat = catalogue
                            .get_or_insert_with(letibot_provider::catalogue::Catalogue::load);
                        format!(
                            "{}/{}",
                            p.name,
                            letibot_provider::name::default_model(
                                p,
                                self.cfg.providers_file.as_deref(),
                                cat
                            )
                        )
                    }
                    Err(_) => continue,
                },
            };
            if name == now || out.contains(&name) {
                continue;
            }
            out.push(name);
            if out.len() == RECENT_MODELS {
                break;
            }
        }
        out
    }

    /// The session is over: let the backend release what it holds and say where
    /// its work went. A host backend says nothing; a firecode one brings its VM
    /// down and names the sibling directory.
    pub fn close_backend(&self) -> Option<String> {
        // A VM going down takes what was running in it, and this is the one door it goes down
        // through: a stop, a failed turn and a shutdown all reach here. Recorded as the kill it
        // was before the guest is gone, so no reader guesses it from the client's exit.
        if self.cfg.placement.is_vm() {
            let _ = self.jobs_lost_with_the_vm();
        }
        // The watchers next: their threads hold weak handles and re-check this
        // flag at most one wait chunk after close, so a session that closes does
        // not keep its host - or its cgroups - alive behind a blocked thread.
        if let Some(w) = &self.job_watch {
            w.stop();
        }
        self.runtime.backend.close()
    }

    /// The session is over and there is nothing to keep: the same teardown as [`Self::close_backend`],
    /// through [`ExecBackend::discard`], so a substrate that would otherwise copy its work back does
    /// not - a child stopped before its first turn ran produced none.
    pub fn discard_backend(&self) -> Option<String> {
        if self.cfg.placement.is_vm() {
            let _ = self.jobs_lost_with_the_vm();
        }
        if let Some(w) = &self.job_watch {
            w.stop();
        }
        self.runtime.backend.discard()
    }

    /// The switch that was waiting for the turn to end, taken: the other half of `set_provider`'s gate. A failure
    /// leaves the session on the model it is on, which is a working session, and says so under its own code.
    pub(crate) fn apply_pending_switch(&mut self) {
        self.apply_the_waiting_switch(
            "the turn has ended, so the switch stands",
            "for this turn to end",
        );
    }

    /// [`Harness::apply_pending_switch`] and [`Harness::apply_a_switch_that_waited`]: `stands` opens
    /// the sentence that says it was made, `waited_for` closes the one that says it was not.
    fn apply_the_waiting_switch(&mut self, stands: &str, waited_for: &str) {
        // A switch that waits for a fold does not wait for a turn. A turn's end is not a compaction,
        // and neither is the start of the turn after a restart, so it stays recorded: said once when
        // it was chosen, and drawn on the pending line until the fold that takes it.
        if matches!(self.pending_switch.as_ref(), Some(p)
            if p.when == SwitchWhen::OnCompaction)
        {
            return;
        }
        let Some(pending) = self.pending_switch.take() else {
            return;
        };
        // Turn's end is the moment a typed line always meant, and the caller's sentence for it is
        // the one the base has always said; a moment that was MISSED is the new case, and says so.
        let how = match pending.when {
            SwitchWhen::TurnEnd => stands.to_string(),
            other => format!(
                "the turn ended before the switch could be made {}, so it stands now",
                other.missed()
            ),
        };
        self.apply_a_pending_switch(pending, &how, waited_for);
    }

    /// The switch whose moment is a fold, taken where the fold lands: `Harness::compact_with`, after
    /// the summary turn has been written. The model the session was on is the one that wrote it -
    /// that is the whole point of the moment - and the round that goes on the new base is the new
    /// model's first. A switch waiting for any other moment is left exactly where it is.
    pub(crate) fn apply_a_switch_the_fold_brought(&mut self) {
        if matches!(self.pending_switch.as_ref(), Some(p)
            if p.when == SwitchWhen::OnCompaction)
        {
            let Some(pending) = self.pending_switch.take() else {
                return;
            };
            let before = self.model_name();
            self.apply_a_pending_switch(
                pending,
                &format!(
                    "this session compacted, and {before} wrote the summary, so the switch stands here"
                ),
                "for this session to compact",
            );
        }
    }

    /// One switch applied and said: `how` is the first half of the row, and the switch's own line
    /// the second. The session row follows it, as a switch made between turns does.
    pub(crate) fn apply_a_pending_switch(
        &mut self,
        pending: PendingSwitch,
        how: &str,
        waited_for: &str,
    ) {
        // The moment is read before `pending` is taken apart by the call below.
        let moment = pending.when;
        let before = self.model_name();
        let mut warms = false;
        match self.set_provider_now(pending.choice, !pending.forced) {
            Ok(line) => {
                // Say on the record WHICH moment this landed at, for a reader of this session that
                // is not this session: a parent's `task_model` answer can only say *queued*, and the
                // child's row in `task_result` says this. The capture is before the move below.
                self.session_registry.note_model_taken(
                    &self.cfg.session_id,
                    &self.model_name(),
                    moment.word(),
                );
                // The session row follows it, as a switch made between turns does: the row is what a
                // restart resumes on, and a deferred switch that only reached this process would
                // expire with it.
                if let Err(why) = self.persist_provider_choice() {
                    self.hub
                        .warn("model_switch_applied", format!("{how}: {line}. {why}"));
                    return;
                }
                self.switch_carried_out(pending.id);
                self.hub
                    .warn("model_switch_applied", format!("{how}: {line}"));
                warms = self.model_name() != before;
            }
            Err(e) => {
                self.switch_not_carried_out(pending.id, &format!("not applied: {e}"));
                self.hub.warn(
                    "model_switch_not_applied",
                    format!(
                        "the switch to `{}` was waiting {waited_for} and could not be made: {e}. \
                         This session stays on `{}`.",
                        pending.model,
                        self.model_name()
                    ),
                );
            }
        }
        self.publish_settings_quietly();
        if warms {
            self.start_warm_up();
        }
    }

    /// A limit's move, made HERE rather than at the turn's end. `switch_on_a_refusal` records the
    /// switch for the span to close, and the round that met the limit is asked again inside this
    /// turn - which means it must go to the model the session is ON, not the one that refused.
    /// `false` when nothing is waiting under `target` (an operator's line took its place) or the
    /// switch cannot be made: the caller then ends the turn as the base always did, on the model
    /// that refused, rather than re-sending to it and meeting the same `429`.
    /// The model a person or a seat chose while a turn ran, still waiting for its moment: `None`
    /// when nothing waits, when a `[fallback]` move recorded it, or when it is the model on now.
    pub(crate) fn chosen_switch_waiting(&self) -> Option<String> {
        self.pending_switch
            .as_ref()
            .filter(|p| !p.forced && p.model != self.model_name())
            .map(|p| p.model.clone())
    }

    pub(crate) fn take_the_fallbacks_move_now(&mut self, target: &str) -> bool {
        let Some(pending) = self.pending_switch.take() else {
            return false;
        };
        if pending.model != target {
            self.pending_switch = Some(pending);
            return false;
        }
        let before = self.model_name();
        self.apply_a_pending_switch(
            pending,
            "the usage limit moved this session, and the round that hit it is asked again here",
            "for this round to be re-sent",
        );
        self.model_name() != before
    }

    /// The switch, on the session row, so a restart brings the session back on what it was switched to. Called where
    /// `publish_settings` is, since the two are one act's halves. `local` is stored BY NAME rather than left NULL,
    /// because a daemon whose default is a provider would otherwise hand a switched-back session straight back.
    pub fn persist_provider_choice(&self) -> std::result::Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let stored = self.model_name();
        store
            .set_provider_choice(&self.cfg.session_id, Some(&stored))
            .map_err(|e| format!("the choice was not written to the session row: {e}"))
    }

    /// The door this session is running on, written down as its own: what
    /// [`Self::restore_provider_choice`] comes back to.
    ///
    /// A child spawned with no `model:` inherits its parent's door and has no switch to write, so
    /// without this a reopened child restores nothing and runs on the daemon's own model. Written
    /// once at the child's open; a store failure is logged and swallowed, since the child runs.
    pub fn keep_the_door_it_runs_on(&self) {
        let Some(store) = &self.store else {
            return;
        };
        let stored = self.model_name();
        if let Err(why) = store.set_provider_choice(&self.cfg.session_id, Some(&stored)) {
            self.hub.warn(
                "child_door_unrecorded",
                format!(
                    "this session's own row could not be told which model it is on ({why}), so a \
                     restart will not bring it back on `{stored}` - it will come back on whatever \
                     its parent is running by then. It is on `{stored}` now."
                ),
            );
        }
    }

    /// The door the row's `model_id` names, when it names one: the fallback for a session whose
    /// `provider_choice` is NULL because nothing ever wrote it (a child, before this).
    ///
    /// Only a DOOR counts. `model_id` on a session of the daemon's own server is that server's
    /// alias, which `models_choice` refuses - and a refusal here says nothing and changes nothing,
    /// so an in-process session is left exactly where it was.
    fn door_from_model_id(&self) -> Option<String> {
        let model_id = self
            .store
            .as_ref()?
            .session(&self.cfg.session_id)
            .ok()
            .flatten()?
            .model_id;
        if model_id.trim().is_empty() {
            return None;
        }
        let (name, model) = crate::slash::split_model_name(&model_id);
        let (choice, _) = crate::slash::models_choice(
            &name,
            model.as_deref(),
            None,
            self.cfg.providers_file.as_deref(),
        )
        .ok()?;
        matches!(choice, crate::slash::ModelChoice::Metered(_)).then_some(model_id)
    }

    /// A resume restores the session's own model, from the row the switch wrote, at both open paths. `None` is never
    /// switched, so the daemon's default stands; `local` is the deliberate switch back, restored as an ACT; a name is
    /// resolved through the same door the switch went through. A preset this build no longer knows leaves the row alone.
    ///
    /// A row with NO recorded switch still says which model the session was on (`model_id`), and that
    /// is the only place a child's door was ever written down - so it is read here rather than left
    /// to the daemon's default.
    pub fn restore_provider_choice(&mut self) -> Option<String> {
        let recorded = self
            .store
            .as_ref()
            .and_then(|s| s.provider_choice(&self.cfg.session_id).ok())
            .flatten()
            .filter(|c| !c.trim().is_empty());
        let stored = match recorded {
            Some(stored) => stored,
            None => self.door_from_model_id()?,
        };
        if let Some(choice) = crate::claude_engine::Choice::parse(&stored) {
            self.cfg.engine = crate::claude_engine::Engine::Claude;
            self.cfg.claude = choice;
            self.restore_claude_turn_cap();
            // The window is Claude Code's to report on the first turn; until then the header has none.
            self.claude_window = None;
            self.publish_settings();
            return Some("restored on Claude Code".into());
        }
        if let Some(choice) = crate::codex_engine::Choice::parse(&stored) {
            self.cfg.engine = crate::claude_engine::Engine::Codex;
            self.cfg.codex = choice;
            // The window is Codex's to report on the first turn; until then the header has none.
            self.codex_window = None;
            self.publish_settings();
            return Some("restored on Codex".into());
        }
        if stored == "local" {
            self.cfg.provider.as_ref()?;
            return match self.set_provider(None) {
                Ok(_) => Some("restored to the local server".into()),
                Err(e) => Some(format!("could not restore the local server: {e}")),
            };
        }
        let (name, model) = match stored.split_once('/') {
            Some((n, m)) => (n.to_string(), Some(m.to_string())),
            None => (stored.clone(), None),
        };
        // Already there: a live session's second caller (a head switching IN, not a
        // resume) must not re-switch it and repaint the settings.
        let already = self
            .cfg
            .provider
            .as_ref()
            .is_some_and(|pc| pc.name == name && pc.model == model);
        if already {
            return None;
        }
        // The file THIS session reads: a row written by a session with its own `providers.toml`
        // names a door that file carries, and the box's own file may never have heard of it.
        match crate::slash::models_choice(
            &name,
            model.as_deref(),
            None,
            self.cfg.providers_file.as_deref(),
        ) {
            Ok((crate::slash::ModelChoice::Metered(choice), _)) => {
                match self.enter_door(Some(choice), true, false) {
                    Ok(_) => Some(format!("restored to {stored}")),
                    Err(e) => Some(format!("could not restore {stored}: {e}")),
                }
            }
            // A fleet model is restored through its own door, which re-checks the vocabulary: the daemon being resumed
            // INTO may have been started on different weights, and skipping that check is the one path into the
            // corruption `set_local_model` exists to refuse.
            Ok((crate::slash::ModelChoice::Local(m), _)) => match self.set_local_model(&m) {
                Ok(_) => Some(format!("restored to {stored}")),
                Err(e) => Some(format!("could not restore {stored}: {e}")),
            },
            // `ModelChoice::Local` is `models_choice("local")`, and `local` is handled by name above,
            // so a row that reached here as local would mean the store spelled it some other way:
            // the honest answer is the daemon default rather than a panic on a fact nobody wrote.
            Ok((crate::slash::ModelChoice::OwnServer, _)) | Err(_) => Some(format!(
                "could not restore {stored}: this build does not know that provider, so the \
                 daemon's own default answers"
            )),
        }
    }
}

/// What one `/props` probe says about switching to a declared local model: the decision, or a refusal naming the fact
/// it is missing. The free function both doors need, so a session switching and a spawn cannot drift. `same_vocab` is
/// the operator's assertion about the WEIGHTS and says nothing about the dialect, which the same-weights arm keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalSwitch {
    /// The target serves the weights this session's vocabulary already tokenizes for, measured by basename or asserted
    /// with `same_vocab = true`: the engine, dialect and vocabulary all stay and only the address moves. A session with
    /// no vocabulary of its own can never take this arm, since there are no weights to be the same as.
    SameWeights,
    /// The target serves other weights: the switch must load their vocabulary and seat their
    /// dialect, and the conversation must be re-rendered into a fork before the first turn on them.
    OtherWeights {
        /// The probe everything here was derived from, for the caller's marker
        /// and its report.
        props: letibot_turn::serving::ServedProps,
        /// The dialect the served template (or the block's assertion) settled on.
        dialect: crate::dialect::Dialect,
        /// The GGUF `/props` named, as a path THIS box must be able to read.
        gguf: std::path::PathBuf,
        /// Set when the served template matched no dialect and the vocabulary's family settled it
        /// instead: the hex sha-256 of those bytes. The switch warns with it.
        unmatched_template_sha: Option<String>,
    },
}

/// Decide a switch to a declared local model from one `/props` probe. Every refusal names the endpoint, what it looked
/// for, and the key that asserts the fact by hand, since it refused names nothing and this is the sentence read at a
/// picker. The daemon's own vocabulary is an `Option`, and with none the decision changes shape rather than refusing.
pub fn local_switch_decision(
    want: &letibot_turn::http::Endpoint,
    m: &letibot_provider::keys::LocalModel,
    vocab: Option<&std::path::Path>,
    // The dialect of the vocabulary this session tokenizes with, or None when there is none to be
    // a family's: a cloud-only daemon and a byte vocabulary have no basis to name a family.
    family: Option<crate::dialect::Dialect>,
) -> Result<LocalSwitch, String> {
    // `same_vocab` is not sampling, so the profile reader files it under `unknown`, where a key it does not interpret
    // belongs. But only where there is a vocabulary to be the same as: a cloud-only daemon has none, so the probe
    // below decides alone.
    let asserted_same = vocab.is_some()
        && m.profile
            .unknown
            .iter()
            .any(|u| u == "same_vocab" || u.starts_with("same_vocab "));
    if asserted_same {
        return Ok(LocalSwitch::SameWeights);
    }
    let props = letibot_turn::serving::served_props(want).map_err(|why| match vocab {
        Some(vocab) => format!(
            "{why}, so this cannot check which weights answer there or which \
             template they render. Put `same_vocab = true` in [model.\"{}\"] to \
             assert they are the ones `{}` tokenizes for, or — if they are other \
             weights — a reachable target that answers /props.",
            m.name,
            vocab.display()
        ),
        None => format!(
            "{why}, so this cannot check which weights answer there or which \
             template they render. This daemon has no vocabulary of its own (it was \
             started for a cloud provider, whose turns need none), so there are no \
             weights here a switch could keep and no vocabulary `same_vocab = true` \
             could assert against: the switch to `{}` needs a reachable target that \
             answers /props and names the GGUF it serves, whose vocabulary and \
             dialect are then loaded from that file.",
            m.name
        ),
    })?;
    let Some(theirs) = props.model_path.clone() else {
        return Err(match vocab {
            Some(vocab) => format!(
                "{} answered /props but named no model_path, so there is no GGUF to \
                 load a vocabulary from. Put `same_vocab = true` in [model.\"{}\"] to \
                 assert by hand that it serves the ones `{}` tokenizes for.",
                want.authority(),
                m.name,
                vocab.display()
            ),
            None => format!(
                "{} answered /props but named no model_path, and this daemon has no \
                 vocabulary of its own that `same_vocab = true` could assert against: \
                 no weights here to keep, none reported there to load. The switch to \
                 `{}` was refused and nothing changed.",
                want.authority(),
                m.name
            ),
        });
    };
    if vocab
        .is_some_and(|vocab| vocab_basename(std::path::Path::new(&theirs)) == vocab_basename(vocab))
    {
        // Same weights carry the same template, so the dialect this session speaks is the dialect they render: nothing
        // to re-derive and the switch is the address move it always was. Unreachable with no vocabulary of our own.
        return Ok(LocalSwitch::SameWeights);
    }
    let choice = dialect_for_target(&props, m, want, family).map_err(|why| {
        format!(
            "{}, so the switch to `{}` at {}{} \
             was refused and nothing changed",
            why,
            m.model,
            want.authority(),
            match vocab {
                // With no vocabulary of this daemon's own, the GGUF the target
                // reported is the only weights this switch could ever have
                // seated - so the refusal names it, which is what is true.
                None => format!(
                    " (it reports its weights at `{theirs}`; this daemon has no \
                     vocabulary of its own, so those are the only weights this \
                     switch could ever have seated)"
                ),
                Some(_) => String::new(),
            }
        )
    })?;
    Ok(LocalSwitch::OtherWeights {
        props,
        dialect: choice.dialect,
        unmatched_template_sha: choice.unmatched_template_sha,
        gguf: std::path::PathBuf::from(theirs),
    })
}

/// Which dialect does this target render? From its own template when it says, from the block's
/// assertion when it cannot, and from the vocabulary's family when the template answers nothing
/// this tree drives: a served template settles it, since it cannot drift from what is rendered,
/// and guessing a dialect is valid ids meaning other words.
fn dialect_for_target(
    props: &letibot_turn::serving::ServedProps,
    m: &letibot_provider::keys::LocalModel,
    want: &letibot_turn::http::Endpoint,
    // The dialect of the vocabulary this session tokenizes with, or None when there is none.
    family: Option<crate::dialect::Dialect>,
) -> Result<crate::dialect::DialectChoice, String> {
    use crate::dialect::{Dialect, DialectChoice, template_sha_hex};
    let all = [Dialect::Glm, Dialect::Qwen];
    // An asserted value that names no dialect is refused rather than dropped: honouring an
    // assertion nobody can read is the regression the profile reader's own test names, one layer
    // down.
    let asserted = m.profile.dialect.as_deref().map(|name| {
        Dialect::parse(name).ok_or_else(|| {
            format!(
                "[model.\"{}\"] asserts `dialect = \"{name}\"`, which is not a dialect \
                 this tree drives; the names are {}",
                m.name,
                all.iter()
                    .map(|d| d.family())
                    .collect::<Vec<_>>()
                    .join(" and ")
            )
        })
    });
    let matched: Vec<Dialect> = props
        .chat_template
        .as_deref()
        .map(|served| {
            all.iter()
                .copied()
                .filter(|d| d.drives_template(served))
                .collect()
        })
        .unwrap_or_default();
    match (matched.as_slice(), asserted) {
        // An unreadable assertion is refused before anything else, with its own
        // sentence: a key nobody can honour must not be stepped over, whatever
        // the template said - the operator wrote it, so it is read or refused.
        (_, Some(Err(why))) => Err(why),
        ([], None) if props.chat_template.is_none() => Err(format!(
            "{} did not report a chat_template, so the dialect cannot be derived \
             from what it renders. Put `dialect = \"glm\"` (or `\"qwen\"`) in \
             [model.\"{}\"] to assert one by hand",
            want.authority(),
            m.name
        )),
        ([], None) => match family {
            // The server reported a template and no dialect drives it. The vocabulary this session
            // tokenizes with is a basis the server cannot mislead: its control tokens resolved as
            // one family, and the fit check in `set_local_model_weights` still refuses if that
            // family's control and stop literals do not resolve in the weights being loaded. So a
            // template edited in its text cannot refuse every start, and cannot be driven
            // with a foreign renderer either. The sha rides so the warning can name the bytes.
            Some(basis) => Ok(DialectChoice {
                dialect: basis,
                unmatched_template_sha: props.chat_template.as_deref().map(template_sha_hex),
            }),
            None => Err(format!(
                "{} reports a chat template {} bytes long (sha {}) that matches no dialect \
                 this tree drives ({}), and this session has no vocabulary whose family could be \
                 the basis. Driving it with either renderer would be a guess about weights it was \
                 not written for. Put `dialect = \"glm\"` (or `\"qwen\"`) in [model.\"{}\"] to \
                 assert one by hand",
                want.authority(),
                props.chat_template.as_deref().map(str::len).unwrap_or(0),
                props
                    .chat_template
                    .as_deref()
                    .map(template_sha_hex)
                    .unwrap_or_default(),
                all.iter()
                    .map(|d| d.family())
                    .collect::<Vec<_>>()
                    .join(" and "),
                m.name
            )),
        },
        ([], Some(Ok(d))) => Ok(DialectChoice::settled(d)),
        ([only], None) => Ok(DialectChoice::settled(*only)),
        ([only], Some(Ok(d))) if *only == d => Ok(DialectChoice::settled(d)),
        ([only], Some(Ok(d))) => Err(format!(
            "{} reports the {} dialect's own chat template, while [model.\"{}\"] \
             asserts `dialect = \"{}\"`. These disagree, and the server's template \
             is the one it renders with — fix the block (or the server) and switch \
             again. Guessing between them is the silent corruption this check exists \
             to refuse.",
            want.authority(),
            only.family(),
            m.name,
            d.family()
        )),
        // Two byte-identical templates would mean two dialects rendering the same bytes, which is
        // unreachable with the dialects this tree ships; the honest answer if it ever happens is a
        // person's, not a first element the compiler would silently pick.
        (many, _) => Err(format!(
            "{} reports a chat template that matches {} dialects this tree drives \
             ({}), which this code cannot choose between",
            want.authority(),
            many.len(),
            many.iter()
                .map(|d| d.family())
                .collect::<Vec<_>>()
                .join(" and ")
        )),
    }
}

/// A declared url's `host:port`, or `None` when it names no usable address. `config` needs it to tell which declared
/// model a session is on, and it asks the same parser the switch used: comparing url text would make two spellings of
/// one address two different models.
pub fn local_url_authority(url: &str) -> Option<String> {
    parse_local_url(url).ok().map(|e| e.authority())
}

/// `http://192.168.1.78:8082` or `192.168.1.78:8082` into an `Endpoint`: a scheme is accepted and discarded, because
/// the operator writes the url they curl, and so is a path, since the client appends its own route.
pub(crate) fn parse_local_url(url: &str) -> Result<Endpoint, String> {
    let rest = url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let authority = rest.split('/').next().unwrap_or("").trim();
    if authority.is_empty() {
        return Err(format!("`{url}` names no host"));
    }
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("`{url}` names no port; write it as HOST:PORT"))?;
    let port: u16 = port
        .parse()
        .map_err(|_| format!("`{port}` in `{url}` is not a port"))?;
    if host.is_empty() {
        return Err(format!("`{url}` names no host"));
    }
    Ok(Endpoint::new(host, port))
}

/// Point a config at a declared local model: its address, the alias to send, the block's sampling and effort, and -
/// when the probe said other weights - their dialect, vocabulary and marker. The one seating a START goes through,
/// so a daemon whose `[default]` names the entry and a child spawned on it seat a session the same way.
pub(crate) fn seat_local_model(
    cfg: &mut Config,
    want: &Endpoint,
    m: &letibot_provider::keys::LocalModel,
    switch: &LocalSwitch,
) {
    cfg.endpoint = want.clone();
    cfg.model = m.model.clone();
    // The entry this session is on, by NAME: a server the operator runs, which a fold must not
    // mistake for the daemon's own in-process one (`Config::fleet_model`).
    cfg.fleet_model = Some(m.name.clone());
    if !m.profile.sampling.is_empty() {
        cfg.sampling = serde_json::Value::Object(m.profile.sampling.clone());
    }
    if let Some(eff) = &m.profile.effort {
        cfg.effort = Some(eff.clone());
    }
    if let LocalSwitch::OtherWeights {
        props,
        dialect,
        gguf,
        unmatched_template_sha: _,
    } = switch
    {
        cfg.dialect = *dialect;
        cfg.vocab_gguf = Some(gguf.clone());
        cfg.media_marker = props.media_marker.clone();
    }
}

/// Do stored ids mean something else under this vocabulary? Yes when one side is the byte vocabulary and the other is
/// not, or both are byte tables of different literals. Two GGUFs are not decided here, and an empty stored source is a
/// row from before the column was filled, taken to be a GGUF.
pub(crate) fn vocab_differs(stored: &str, current: &str) -> bool {
    let bytes = |s: &str| s.starts_with(letibot_tokencore::BYTES_SOURCE);
    match (bytes(stored), bytes(current)) {
        (false, false) => false,
        (true, true) => stored != current,
        _ => true,
    }
}

/// What is left over when `git worktree add -b <branch>` fails: a branch an earlier child left
/// behind, or a registration whose directory is gone. Said with the commands that clear it; empty
/// when neither is the cause.
pub(crate) fn leftover_hint(workspace: &str, branch: &str, err: &str) -> String {
    let mut hint = String::new();
    let branch_left = git_in(
        workspace,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok();
    if branch_left {
        hint.push_str(&format!(
            " The branch `{branch}` already exists — left by an earlier child. If it is landed \
             or abandoned, `git branch -D {branch}` (after `git worktree prune`) frees the name; \
             otherwise use another `slug`."
        ));
    }
    if err.contains("already registered") || err.contains("locked") || err.contains("missing") {
        hint.push_str(
            " A worktree registration whose directory is gone is in the way: `git worktree \
             prune` clears it (`git worktree unlock <path>` first if it is locked).",
        );
    }
    hint
}

/// Tell `key` to session `me` once: once per daemon in `told` and once across restarts in `queue_told`, so a
/// restarted daemon that re-reads a red tip does not tell it again. A store that cannot answer is not a reason to stay
/// silent.
pub(crate) fn told_once(
    told: &mut std::collections::HashSet<String>,
    store: &letibot_tokencore::store::Store,
    me: &str,
    key: String,
) -> bool {
    if !told.insert(key.clone()) {
        return false;
    }
    store
        .tell_once(
            &format!("told:{me}:{key}"),
            crate::mergequeue::gate::now_ms(),
        )
        .unwrap_or(true)
}

/// Does `pc`'s key fail to resolve: the one failure a pasted key fixes?
///
/// `file` is the session's `providers.toml`: `registry::lookup` and `keys::resolve` both answer
/// for it. Resolved against the box's file instead, a `hosting = "self"` door the session names
/// would read as missing a key it never needed.
pub(crate) fn key_is_missing(
    pc: &crate::config::ProviderConfig,
    file: Option<&std::path::Path>,
) -> bool {
    let Ok(preset) = letibot_provider::registry::lookup(&pc.name, file) else {
        return false;
    };
    matches!(
        letibot_provider::keys::resolve(preset, pc.api_key.as_deref(), file),
        Err(letibot_provider::keys::KeyError::Missing { .. })
    )
}

/// Would a key saved to providers.toml be the one used? Not when the command line (`--api-key`) or
/// the environment supplies it: both come first in the resolution order, so asking would save a key
/// that is then ignored. `file` is the session's `providers.toml`, for [`key_is_missing`]'s reason.
pub(crate) fn key_is_replaceable(
    pc: &crate::config::ProviderConfig,
    file: Option<&std::path::Path>,
) -> bool {
    if pc.api_key.is_some() {
        return false;
    }
    let Ok(preset) = letibot_provider::registry::lookup(&pc.name, file) else {
        return false;
    };
    match letibot_provider::keys::resolve(preset, None, file) {
        Ok(c) => !c.from.starts_with('$'),
        Err(_) => true,
    }
}

/// Why a pasted key cannot be saved, or `None` when it can. providers.toml is parsed by hand
/// (`keys::parse_file`): a `#` anywhere starts a comment and quotes are stripped, not escaped, so
/// such a key would be saved and read back as something else.
fn unsavable_key(k: &str) -> Option<&'static str> {
    if k.is_empty() {
        Some("it was empty")
    } else if k.contains('#') || k.contains('"') {
        Some("it contains `#` or `\"`, which providers.toml cannot hold")
    } else if k.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Some("it contains a space or a control character — likely a paste of more than the key")
    } else {
        None
    }
}

/// How long the key card waits for an answer - longer than sudo's 120 s, because this one
/// may send somebody to a provider's website to make a key.
pub(crate) const KEY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(600);

/// Why a session on the byte vocabulary cannot be pointed at a local model.
pub(crate) const NO_VOCAB_FOR_LOCAL: &str = "this daemon has no model vocabulary — it was started for a cloud provider, whose \
     turns need none — and a local llama-server reads token ids computed here. Start a \
     daemon with --vocab <the served model's GGUF> to run on a local model.";

/// Why a turn on a daemon with no model chosen is refused - see `Parts::load`.
pub(crate) const NO_MODEL_CHOSEN: &str = "no model is chosen for this session: this box has no local \
     model's vocabulary (GGUF) and no cloud provider. `/models` picks one — a cloud model asks \
     for its key once, and becomes this box's default.";

/// The sentence a window move appends to the switch's report, with the conversation's size in the
/// units of the window it is compared against: a metered model counts with the provider's, whose
/// figure is smaller than the ledger's by the reasoning rows it is never sent - `wall.rs`'s rule.
fn window_moved(
    cfg: &crate::config::Config,
    was: Option<u64>,
    now: u64,
    ledger_tokens: u64,
) -> String {
    let resident = match cfg.provider.is_some() {
        // An unmeasured provider count is the ledger's own figure until a round measures the ratio.
        true => cfg.provider_tokens(ledger_tokens).unwrap_or(ledger_tokens),
        false if cfg.ledger_is_bytes() => cfg.shown_ledger_tokens(ledger_tokens, true),
        false => ledger_tokens,
    };
    let mut said = match was {
        Some(old) => format!(". Context window {old} → {now}"),
        None => format!(". Context window now {now}"),
    };
    // The consequence, not just the number: being told after the turn that it had to
    // compact is too late, and a move to a SMALLER box is where it bites.
    if over_the_window(resident, cfg.headroom(), now) {
        said.push_str(&format!(
            "; this conversation is {resident} token(s), so the next turn compacts first"
        ));
    }
    said
}

/// The sentence a switch waiting for `when` is said by: the one the head draws on its status row
/// and a shortcut's stash publishes before the turn has read it, so both say the same thing.
pub(crate) fn pending_said(now: &str, target: &str, when: SwitchWhen) -> String {
    match when {
        SwitchWhen::TurnEnd => {
            format!("turns go to {target} when this turn ends; this one finishes on {now}")
        }
        SwitchWhen::NextRound => format!(
            "turns go to {target} at the next round; the call in flight and its tool calls finish on {now}"
        ),
        SwitchWhen::Now => format!(
            "the call in flight on {now} is cancelled and asked again on {target} once; what this \
             turn already produced stays"
        ),
        SwitchWhen::OnCompaction => format!(
            "turns go to {target} when this session next compacts; {now} writes the summary and \
             the switch stands where the fold lands"
        ),
    }
}

/// [`pending_said`] with the target door's seats folded in when its server says every one is
/// working: an explicit switch stands anyway, and the answer says the round waits for a seat there.
pub(crate) fn pending_said_with(
    now: &str,
    target: &str,
    when: SwitchWhen,
    full: Option<(usize, usize)>,
) -> String {
    let said = pending_said(now, target, when);
    match full {
        Some((busy, capacity)) => {
            format!("{said}; {}", super::seats::seat_wait_clause(busy, capacity))
        }
        None => said,
    }
}

/// What came of telling a session's running children about a model: `told` of them took the line,
/// and `nothing` names the ones that could not and why - so the operator's reply never says *every
/// child* when one queue was shut.
pub(crate) fn told_line(told: usize, nothing: &[String]) -> String {
    let took = match told {
        0 => "no running subagent".to_string(),
        1 => "1 running subagent was told".to_string(),
        n => format!("{n} running subagents were told"),
    };
    match nothing.is_empty() {
        true => took,
        false => format!("{took}; {} could not be", nothing.join(", ")),
    }
}

/// Whether a conversation of `resident` tokens is over a window of `window`, once the wall's
/// headroom is reserved: the one rule `window_moved`'s sentence and the switch card's are both
/// decided by.
pub(crate) fn over_the_window(resident: u64, headroom: u64, window: u64) -> bool {
    resident.saturating_add(headroom) >= window
}

#[cfg(test)]
mod window_moved_tests {
    use super::window_moved;
    use crate::config::Config;

    /// The number in the sentence is the window's own unit. The ledger over-counts a cloud
    /// conversation by the reasoning rows the provider is never sent, so a raw count claimed a
    /// compaction the next turn would not need.
    #[test]
    fn the_conversations_size_is_measured_in_the_windows_own_units() {
        let mut cfg = Config::for_this_box("/nonexistent-workspace");
        cfg.provider = Some(crate::config::ProviderConfig {
            name: "deepseek".into(),
            model: Some("deepseek-chat".into()),
            api_key: None,
            thinking: false,
        });
        // The ratio this tree measures on this box: the ledger over-counts by 49%.
        cfg.ledger_scale = Some((100, 51));
        cfg.context_window = Some(60_000);

        let ledger = 60_000u64;
        let quiet = window_moved(&cfg, None, 60_000, ledger);
        assert!(
            !quiet.contains("compacts first"),
            "30600 tokens plus the headroom is under the window: {quiet}"
        );
        // The control: the same conversation counted in the ledger's units does claim it.
        let mut raw = cfg.clone();
        raw.ledger_scale = None;
        let loud = window_moved(&raw, None, 60_000, ledger);
        assert!(
            loud.contains("this conversation is 60000 token(s)"),
            "an unmeasured count is the ledger's own figure, and that is what over-counted: {loud}"
        );

        // And when it does claim, the sentence names the window's unit too.
        let over = window_moved(&cfg, Some(120_000), 30_000, ledger);
        assert!(over.contains("Context window 120000 → 30000"), "{over}");
        assert!(
            over.contains("this conversation is 30600 token(s)"),
            "{over}"
        );
    }
}

#[cfg(test)]
mod vocab_differs_tests {
    use super::vocab_differs;

    #[test]
    fn only_a_move_into_or_out_of_bytes_or_between_byte_tables_differs() {
        let (q, g) = ("bytes:aaaaaaaaaaaa", "bytes:bbbbbbbbbbbb");
        assert!(!vocab_differs(q, q));
        assert!(vocab_differs(q, g), "two byte tables mean different ids");
        assert!(vocab_differs(q, "/m/Qwen.gguf"));
        assert!(vocab_differs("/m/Qwen.gguf", q));
        // Two GGUFs are the operator's binding, refused at the switch, not here.
        assert!(!vocab_differs("/m/Qwen.gguf", "/other/Qwen.gguf"));
        // A row from before the column was filled is a GGUF row.
        assert!(!vocab_differs("", "/m/Qwen.gguf"));
        assert!(vocab_differs("", q));
    }
}
