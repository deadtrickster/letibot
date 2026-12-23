//! The context wall: the provider's count, compaction, and the backstop.

use super::*;

/// A ledger and its items, built row by row with tokens of a given count - the
/// shape `Session::append_items` keeps (one row per item), with no vocabulary.
struct Wall {
    ledger: letibot_tokencore::ledger::TokenLedger,
    items: Vec<TranscriptItem>,
}

impl Wall {
    fn new(prefix: usize) -> Wall {
        Wall {
            ledger: letibot_tokencore::ledger::TokenLedger::new("t-wall", &vec![1; prefix])
                .expect("a ledger"),
            items: Vec::new(),
        }
    }
    fn push(&mut self, item: TranscriptItem, tokens: usize) -> &mut Wall {
        let id = format!("t-wall.{}", self.items.len());
        self.ledger
            .append(&id, &vec![2; tokens])
            .expect("an append");
        self.items.push(item);
        self
    }
    fn sent(&mut self, tokens: usize) -> &mut Wall {
        self.push(
            TranscriptItem::System {
                text: "sent".into(),
                origin: SystemOrigin::Update,
            },
            tokens,
        )
    }
    fn thought(&mut self, tokens: usize) -> &mut Wall {
        self.push(
            TranscriptItem::Reasoning {
                text: "thinking".into(),
                field: letibot_transcript::ReasoningField::ReasoningContent,
                truncated: false,
            },
            tokens,
        )
    }
    fn len(&self) -> u64 {
        self.ledger.len() as u64
    }
    fn anchor(&self, provider: u64) -> super::WallAnchor {
        super::WallAnchor {
            transcript: "t-wall".into(),
            ledger: self.len(),
            provider,
            measured: true,
            scale: None,
        }
    }
}

fn deepseek_window() -> Config {
    let mut cfg = Config::for_this_box("/tmp");
    cfg.context_window = Some(1_000_000);
    cfg.auto_compact = true;
    cfg
}

/// a reasoning-heavy history is judged at the window's REAL edge. The provider counted 880k over a ledger ~3.4x
/// that, so the ratio reading put it past the wall and compacted a conversation with 108k of its window free.
#[test]
fn a_reasoning_heavy_history_meets_the_wall_at_the_providers_count() {
    let mut w = Wall::new(20_000);
    // ~3.4 ledger tokens per provider token: 880k sent, ~2.1M of thought.
    for _ in 0..100 {
        w.sent(8_600).thought(21_400);
    }
    let anchor = w.anchor(880_000);
    let at_round = w.len();
    w.thought(200_000).sent(12_000);

    let (_, now) =
        super::roll_resident(&anchor, "t-wall", &w.ledger, &w.items, &[], 0, true, false);
    assert_eq!(
        now.tokens, 892_000,
        "the provider's 880k + the 12k it will be sent"
    );
    assert_eq!(now.measured, Some(880_000));
    assert_eq!(now.since, 12_000);

    let mut cfg = deepseek_window();
    cfg.ledger_scale = Some((w.len(), now.tokens));
    assert!(
        !cfg.should_compact(w.len()),
        "892k of 1M is not the wall (937.5k); compacting here is 27% early"
    );
    assert_eq!(
        cfg.shown_tokens(w.len()),
        892_000,
        "the line prints the same count"
    );
    // The old reading, for the record: the round's ratio applied to today's ledger.
    let old = (w.len() as u128 * 880_000 / at_round as u128) as u64;
    assert!(
        old > 937_500,
        "the ratio reading put it past the wall: {old}"
    );

    // And at the real edge it fires: a 50k tool result takes it to 942k.
    w.sent(50_000);
    let (_, now) =
        super::roll_resident(&anchor, "t-wall", &w.ledger, &w.items, &[], 0, true, false);
    assert_eq!(now.tokens, 942_000);
    cfg.ledger_scale = Some((w.len(), now.tokens));
    assert!(
        cfg.should_compact(w.len()),
        "942k + 62.5k reserve is past 1M"
    );
}

/// a restart whose last append was a notice comes back at the provider's count, and does not compact. Measured: a
/// session the provider counted at ~740k compacted to 75k, because the stored pair's ledger no longer EQUALLED the
/// rebuilt one, so the window went unscaled.
#[test]
fn a_restart_after_a_notice_recovers_the_providers_count_and_does_not_compact() {
    let mut w = Wall::new(20_000);
    for _ in 0..100 {
        w.sent(7_200).thought(26_900);
    }
    // The last round: its prompt was this long, and the provider counted 740k.
    let (stored_ledger, stored_provider) = (w.len(), 740_000u64);
    // Then the round's reply (thought and a short answer) and a notice.
    w.thought(40_000).sent(1_500).sent(600);

    let anchor =
        super::recovered_scale(Some(stored_provider), Some(stored_ledger), w.len() as usize)
            .expect("a later append does not throw the count away");
    let anchor = super::WallAnchor {
        transcript: "t-wall".into(),
        ledger: anchor.0,
        provider: anchor.1,
        measured: true,
        scale: None,
    };
    let (_, now) =
        super::roll_resident(&anchor, "t-wall", &w.ledger, &w.items, &[], 0, true, false);
    assert_eq!(now.tokens, 742_100, "740k + the answer and the notice");

    let mut cfg = deepseek_window();
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "deepseek".into(),
        ..Default::default()
    });
    cfg.ledger_scale = Some((w.len(), now.tokens));
    assert!(
        w.len() > 3_400_000,
        "the ledger is the 3.45M the log printed"
    );
    assert!(
        !cfg.should_compact(w.len()),
        "742k of 1M must not compact on the first idle pass after a restart"
    );
    assert!(!cfg.tokens_are_unscaled());
}

/// A fork re-bases the count on the new base, rather than applying the
/// history's ratio to a summary whose reasoning share is nothing like it; and a
/// local session counts every row, because its prompt IS the ledger.
#[test]
fn a_fork_rebases_the_count_and_a_local_session_counts_the_ledger() {
    let mut w = Wall::new(5_000);
    w.sent(1_000).thought(4_000).sent(2_000);
    let stale = super::WallAnchor {
        transcript: "t-before-the-fork".into(),
        ledger: 3_000_000,
        provider: 900_000,
        measured: true,
        scale: None,
    };
    let (rebased, now) =
        super::roll_resident(&stale, "t-wall", &w.ledger, &w.items, &[], 0, true, false);
    assert_eq!(
        now.tokens, 8_000,
        "prefix + what is sent, the thought left out"
    );
    assert_eq!(now.measured, None, "nothing measured the new base yet");
    assert_eq!(rebased.ledger, w.len());
    assert!(!rebased.measured);
    // The next roll adds only what came after the re-base.
    w.sent(500);
    let (_, next) =
        super::roll_resident(&rebased, "t-wall", &w.ledger, &w.items, &[], 0, true, false);
    assert_eq!(next.tokens, 8_500);

    // Local: the ledger is the prompt, reasoning and all.
    let anchor = super::WallAnchor {
        transcript: "t-wall".into(),
        ledger: u64::from(w.ledger.prefix_len()),
        provider: 5_000,
        measured: true,
        scale: None,
    };
    let (_, local) =
        super::roll_resident(&anchor, "t-wall", &w.ledger, &w.items, &[], 0, false, false);
    assert_eq!(local.tokens, w.len(), "ratio 1 by construction");
}

/// A fork of a metered session is sized in the provider's units, not the ledger's bytes: a reingested transcript's sent
/// rows came to 1,276,902 bytes where deepseek had counted 598k, so the estimate fired an ordinary fold of a
/// conversation with 400k of its window free. The sent-to-provider ratio carries across the fork.
#[test]
fn a_fork_of_a_byte_ledger_is_sized_by_the_last_measured_ratio() {
    let mut w = Wall::new(120_000);
    for _ in 0..100 {
        w.sent(11_569).thought(7_906);
    }
    let at = w.len();
    let scale = super::sent_scale(&w.ledger, &w.items, &[], at, 0, 598_000, true, false);
    assert_eq!(
        scale,
        Some((1_276_900, 598_000)),
        "sent bytes, reasoning left out"
    );
    let measured = super::WallAnchor {
        transcript: "t-before-the-reseat".into(),
        ledger: at,
        provider: 598_000,
        measured: true,
        scale,
    };
    // The reseat carries the same rows onto a new transcript.
    let (rebased, now) = super::roll_resident(
        &measured,
        "t-wall",
        &w.ledger,
        &w.items,
        &[],
        0,
        true,
        false,
    );
    assert_eq!(now.tokens, 598_000, "the same conversation, the same count");
    assert_eq!(rebased.scale, scale, "the ratio rides the fork");
    let mut cfg = deepseek_window();
    cfg.ledger_scale = Some((w.len(), now.tokens));
    assert!(!cfg.should_compact(w.len()), "598k of 1M is not the wall");

    // And a delta after a measurement is converted the same way: 10k bytes sent.
    w.sent(10_000);
    let (_, next) = super::roll_resident(
        &measured,
        "t-before-the-reseat",
        &w.ledger,
        &w.items,
        &[],
        0,
        true,
        false,
    );
    assert_eq!(next.tokens, 598_000 + 4_683, "10k bytes at 598000/1276900");
    assert_eq!(next.since, 4_683);

    // Local: no ratio, the ledger is the prompt.
    assert_eq!(
        super::sent_scale(&w.ledger, &w.items, &[], at, 0, 598_000, false, false),
        None
    );
}

/// A round that carries tools echoes its reasoning, so the count of what will be sent includes it: before this,
/// a thought written after the last measurement was left out and the wall was short by a round's thought. A request
/// with no tools is sent without it and counts nothing.
#[test]
fn a_round_that_carries_tools_counts_the_reasoning_it_echoes() {
    let mut w = Wall::new(20_000);
    w.sent(10_000);
    let anchor = w.anchor(9_000);
    w.thought(40_000).sent(2_000);

    let (_, echoed) =
        super::roll_resident(&anchor, "t-wall", &w.ledger, &w.items, &[], 0, true, true);
    assert_eq!(
        echoed.tokens,
        9_000 + 42_000,
        "9000 measured + the 40000 thought and the 2000 sent after it"
    );
    assert_eq!(echoed.since, 42_000);

    let (_, withheld) =
        super::roll_resident(&anchor, "t-wall", &w.ledger, &w.items, &[], 0, true, false);
    assert_eq!(
        withheld.tokens, 11_000,
        "no tools, so the thought is not sent"
    );

    // Local: the ledger is the prompt whatever the tools are.
    let local = super::WallAnchor {
        transcript: "t-wall".into(),
        ledger: u64::from(w.ledger.prefix_len()),
        provider: 20_000,
        measured: true,
        scale: None,
    };
    let (_, counted) =
        super::roll_resident(&local, "t-wall", &w.ledger, &w.items, &[], 0, false, false);
    assert_eq!(counted.tokens, w.len(), "the ledger IS the prompt");
}

/// The closing line names its unit and says when the after-count is an estimate.
#[test]
fn the_compacted_line_is_one_unit_said_once() {
    let base = super::Resident {
        tokens: 75_408,
        measured: None,
        since: 0,
    };
    let said = super::compacted_line(937_686, base, "deepseek tokens", true);
    // An estimate is labelled as one: ≈ 1,039,055 printed and
    // judged as if measured; the provider then counted 507,355.
    assert!(
        said.starts_with("compacted: 937686 → ≈ 75408 deepseek tokens resident"),
        "{said}"
    );
    assert!(
        said.contains("estimated until the next round measures it"),
        "{said}"
    );
    assert_eq!(
        super::compacted_line(240_000, base, "tokens", false),
        "compacted: 240000 → 75408 tokens resident."
    );
}

/// The daemon's log line for a compaction is the sentence the head is given, with the cut remark
/// only this door has to say: the two are read side by side, and they must not describe one
/// compaction two ways.
#[test]
fn the_compactions_log_line_is_the_sentence_the_screen_carries() {
    let sentence = "compacted: 940188 → 9181 tokens, on transcript s-1#t2. 7 item(s) of the most \
                    recent exchange(s) were carried over verbatim rather than summarised.";
    assert_eq!(
        super::wall::compaction_logged(sentence, ""),
        sentence,
        "the log says what the row says, word for word"
    );
    // The one thing the sentence has no room for, and only the automatic door has to say.
    let cut = crate::sessions::SUMMARY_CUT_OFF;
    assert_eq!(
        super::wall::compaction_logged(sentence, cut),
        format!("{sentence}{cut}")
    );
    // And it is not the resident line: no transcript, no after-count in the head's units, which is
    // the disagreement this pins.
    let base = super::Resident {
        tokens: 9_181,
        measured: None,
        since: 0,
    };
    assert_ne!(
        super::wall::compaction_logged(sentence, ""),
        super::compacted_line(940_188, base, "tokens", false)
    );
}

/// The wall's turn failure is the provider's count with its unit: the head drew a ledger pair with no unit against a
/// window nobody configured, while the log for the same wall named the provider's two.
#[test]
fn the_wall_failure_says_the_providers_count_and_names_its_unit() {
    let said = super::HarnessError::ContextWall {
        rounds: 1,
        resident: 53_978,
        window: 40_000,
        unit: "deepseek tokens".into(),
        ledger: (56_466, 41_843),
        work: super::Worktree::Clean,
    }
    .to_string();
    assert!(
        said.starts_with(
            "stopped after 1 round(s) at the context wall: 53978 of 40000 deepseek \
                 tokens resident (56466 of 41843 ledger tokens) and the next round"
        ),
        "{said}"
    );
    // A local session: the ledger IS the count, so it is said once.
    let local = super::HarnessError::ContextWall {
        rounds: 2,
        resident: 31_000,
        window: 32_768,
        unit: "tokens".into(),
        ledger: (31_000, 32_768),
        work: super::Worktree::Clean,
    }
    .to_string();
    assert!(
        local.starts_with(
            "stopped after 2 round(s) at the context wall: 31000 of 32768 tokens \
                 resident and the next round"
        ),
        "{local}"
    );
}

/// The sentence about committed work at the wall is `git status --porcelain`'s answer, read at the
/// moment of the wall - never the daemon's claim about the turn. MEASURED: a wall reached with 28
/// files uncommitted (the live lab2x1 session) said *everything this turn produced is committed*,
/// and an operator who reads that stops looking.
#[test]
fn the_walls_sentence_about_committed_work_is_gits_answer_and_not_the_daemons() {
    // The phrase itself: the claim is only ever made of a clean tree, and `git status` is what made
    // it. Lowercase, because it is the second half of one sentence.
    const SAID: &str = "everything this turn produced is committed";

    // A dirty tree: the count, and never the word committed on its own.
    let dirty = super::HarnessError::ContextWall {
        rounds: 3,
        resident: 250_000,
        window: 262_144,
        unit: "darwin tokens".into(),
        ledger: (840_000, 881_000),
        work: super::Worktree::Dirty {
            n: 28,
            path: "/home/dead/Projects/llama.cpp-cachetier".into(),
        },
    }
    .to_string();
    assert!(
        dirty.contains("28 file(s) are NOT committed"),
        "a dirty tree names the count: {dirty}"
    );
    assert!(
        dirty.contains("/home/dead/Projects/llama.cpp-cachetier"),
        "and where git read it: {dirty}"
    );
    assert!(
        !dirty.contains(SAID),
        "a dirty tree never says the work is committed: {dirty}"
    );

    // A clean tree may say so, and says how it knows.
    let clean = super::HarnessError::ContextWall {
        rounds: 3,
        resident: 250_000,
        window: 262_144,
        unit: "darwin tokens".into(),
        ledger: (840_000, 881_000),
        work: super::Worktree::Clean,
    }
    .to_string();
    assert!(
        clean.contains("`git status --porcelain` in the workspace is clean"),
        "{clean}"
    );
    assert!(clean.contains(SAID), "{clean}");
    // No repository: it cannot tell, and says that rather than either answer.
    let unknown = super::HarnessError::ContextWall {
        rounds: 3,
        resident: 250_000,
        window: 262_144,
        unit: "darwin tokens".into(),
        ledger: (840_000, 881_000),
        work: super::Worktree::Unknown("fatal: not a git repository".into()),
    }
    .to_string();
    assert!(unknown.contains("It cannot tell"), "{unknown}");
    assert!(
        unknown.contains("not a git repository"),
        "and quotes git: {unknown}"
    );
    assert!(!unknown.contains(SAID), "{unknown}");
}

/// The estimate-miss warning says the three things a reader needs: what the fold promised, what the
/// provider counted, and what the base spends its room on - because *the estimate was wrong* on its
/// own is a number nobody can act on.
#[test]
fn the_estimate_miss_names_the_promise_the_count_and_the_items() {
    let kept = vec![
        crate::wall::Kept {
            what: "`bash` sed -n '1,400p' tools/server/server-slot-sched.cpp".into(),
            tokens: 14_193,
        },
        crate::wall::Kept {
            what: "a thinking row".into(),
            tokens: 12_090,
        },
        crate::wall::Kept {
            what: "the record".into(),
            tokens: 8_251,
        },
    ];
    let said = super::wall::estimate_missed(
        crate::wall::Fold::Ordinary,
        56_672,
        245_784,
        262_144,
        16_384,
        &kept,
    );
    assert!(
        said.starts_with("the ordinary fold's base was estimated at 56672 of 262144"),
        "{said}"
    );
    assert!(
        said.contains("the provider counted 245784: 189112 more than the estimate"),
        "{said}"
    );
    assert!(
        said.contains("over the 245760 the next round needs"),
        "the target, named: {said}"
    );
    for what in [
        "`bash` sed -n '1,400p' tools/server/server-slot-sched.cpp (14193 tokens)",
        "a thinking row (12090 tokens)",
        "the record (8251 tokens)",
    ] {
        assert!(said.contains(what), "`{what}` is not in {said}");
    }
    // And with nothing to name it says that, rather than an empty list.
    let bare = super::wall::estimate_missed(crate::wall::Fold::Sliced, 10, 900, 1_000, 100, &[]);
    assert!(
        bare.contains("Nothing in the base is large enough to name"),
        "{bare}"
    );
}

/// Round 0 stops only past the window; later rounds inside the reserve (defect D).
#[test]
fn round_zero_stops_past_the_window_and_later_rounds_inside_the_reserve() {
    assert!(!super::wall_stops_round(0, 39_000, 5_000, 2_500, 40_000));
    assert!(super::wall_stops_round(0, 40_001, 5_000, 2_500, 40_000));
    assert!(super::wall_stops_round(1, 37_500, 5_000, 2_500, 40_000));
    assert!(!super::wall_stops_round(1, 37_499, 5_000, 2_500, 40_000));
    // Message zero alone past the window: nothing a compaction can fix, so round 0
    // is left to the server rather than stopped into a compaction known to fail.
    assert!(!super::wall_stops_round(0, 5_600, 5_443, 128, 512));
}

/// A fresh provider is no reason to refuse: a ledger count nothing measured is not a token count,
/// so round 0 is attempted and the provider's refusal folds, while a ratio measured on the model
/// before a switch is an estimate that may decide. The two rules must not become one.
#[test]
fn a_fresh_provider_is_judged_by_the_scale_the_model_before_it_measured() {
    // The session's own numbers.
    let ledger = 2_708_271u64;
    let measured = crate::config::CarriedScale {
        model: "deepseek/deepseek-flash".into(),
        ledger: 2_704_409,
        provider: 792_991,
    };
    let mut cfg = deepseek_window();
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "glm-coding".into(),
        model: Some("glm-5.3".into()),
        ..Default::default()
    });
    assert_eq!(
        cfg.wall_basis(),
        crate::config::WallBasis::Unmeasured,
        "a switch clears the measurement"
    );

    // One `if` for the whole of it. The arithmetic still says the prompt is past the
    // window - that is the log line above - so the decision has to be about the count,
    // not about the arithmetic.
    let window = cfg.planning_window().expect("the provider's window");
    assert_eq!(
        window, 1_000_000,
        "with nothing measured it is the raw window"
    );
    assert!(
        super::wall_stops_round(0, ledger, 20_000, cfg.headroom(), window),
        "the arithmetic that stopped the session"
    );
    assert!(
        !super::wall_stops_this_round(0, ledger, 20_000, cfg.headroom(), window, cfg.wall_basis()),
        "an unmeasured count must not stop the first round: it is bytes against tokens"
    );
    // Between rounds it is the reserve again, and the wall still fires there.
    assert!(super::wall_stops_this_round(
        1,
        ledger,
        20_000,
        cfg.headroom(),
        window,
        crate::config::WallBasis::Unmeasured
    ));

    // Now the same session with the ratio it had measured a moment earlier.
    cfg.carried_scale = Some(measured.clone());
    assert_eq!(
        cfg.wall_basis(),
        crate::config::WallBasis::Carried("deepseek/deepseek-flash")
    );
    assert_eq!(cfg.carried_note(), Some("deepseek/deepseek-flash"));
    assert!(!cfg.tokens_are_unscaled(), "carried is not unmeasured");
    let shown = cfg.shown_tokens(ledger);
    assert!(
        shown < 1_000_000,
        "the same history on glm's side of the window: {shown}"
    );
    let window = cfg.planning_window().expect("the provider's window");
    assert!(
        window > ledger,
        "the window in the ledger's units is the whole point: {window}"
    );
    assert!(
        !super::wall_stops_this_round(0, ledger, 20_000, cfg.headroom(), window, cfg.wall_basis()),
        "an estimate may decide, and this one says the prompt fits"
    );
    // And the pre-emptive door judges it by the estimate: 2,708,271 ledger bytes are 677,067
    // tokens at four bytes each - under the wall, where the raw count was past it. The refused
    // door - the provider's own answer - is untouched by this and compacts when it is refused.
    assert_eq!(
        crate::config::estimated_before_a_scale(None, ledger, true),
        677_067
    );
    assert!(!cfg.pre_emptive_compact(ledger, true, None, true));

    // A measurement on the new model replaces the estimate, which is the whole design.
    cfg.ledger_scale = Some((ledger, shown));
    assert_eq!(cfg.carried_note(), None);
    assert_eq!(cfg.wall_basis(), crate::config::WallBasis::Measured);

    // And a carried pair never converts a LOCAL session. Coming home means the engine
    // sends its own token ids and the ledger IS the prompt: a cloud ratio applied there
    // would be a conversion of a count into something it is not.
    let mut local = deepseek_window();
    local.carried_scale = Some(measured);
    assert_eq!(local.scale(), None);
    assert_eq!(local.shown_tokens(1_000), 1_000);
    assert!(
        !local.tokens_are_unscaled(),
        "a local session is not unscaled"
    );
}

/// A switch that fails says how to go back: the notice, its 4xx gate, and the command an operator can type. Measured
/// on a session whose screen said `FAILED - http 400: messages.content.type is invalid`, where the way back was the
/// operator's memory.
#[test]
fn a_switch_that_fails_names_the_model_before_it_and_the_command_back() {
    let said = super::switch_back_said("deepseek/deepseek-flash", "glm-coding/glm-5.3", 400);
    assert!(
        said.contains("`/models deepseek/deepseek-flash`"),
        "the command is spelled the way `/models` takes it: {said}"
    );
    assert!(said.contains("glm-coding/glm-5.3"), "{said}");
    assert!(said.contains("http 400"), "{said}");

    // A refusal of what was sent is 4xx and not 429. Everything else is a fact
    // about the endpoint or about patience, and neither is a reason to leave a model.
    let status = |code: u16| {
        super::HarnessError::Turn(super::TurnFailure::Http(letibot_turn::HttpError::Status {
            code,
            body: "messages.content.type is invalid".into(),
            retry_after: None,
        }))
    };
    assert_eq!(super::provider_refusal(&status(400)), Some(400));
    assert_eq!(super::provider_refusal(&status(404)), Some(404));
    assert_eq!(super::provider_refusal(&status(429)), None, "the ladder's");
    assert_eq!(
        super::provider_refusal(&status(500)),
        None,
        "the endpoint's"
    );
    assert_eq!(
        super::provider_refusal(&super::HarnessError::Setup("no key".into())),
        None
    );
}

/// Infinity is `0`, and it is one line, so it gets one test: `0` reaching the loop as `0` would mean a turn that may
/// take no rounds at all, the exact opposite, and it is the kind of inversion that looks right in a diff.
#[test]
fn a_zero_backstop_is_unbounded_and_every_other_number_is_itself() {
    assert_eq!(super::round_backstop(0), usize::MAX, "0 means no bound");
    assert_eq!(super::round_backstop(1), 1);
    assert_eq!(super::round_backstop(200), 200);
    // And the default is the unbounded one, which is the half of this the
    // operator actually asked for.
    assert_eq!(
        super::round_backstop(Config::for_this_box("/tmp").max_tool_rounds),
        usize::MAX
    );
}

/// `next` is the offset to ask at, not a count, and it stops at the end: a pane pages by handing it straight back, and
/// it has to be `None` exactly when the ring holds nothing further, or the pane offers a page that comes back empty and
/// reads as the job's end.
#[test]
fn a_job_window_names_the_next_offset_until_the_ring_runs_out() {
    let slice = |from, to, produced, dropped, retained| letibot_tools::exec::OutputSlice {
        bytes: Vec::new(),
        from,
        to,
        produced,
        dropped,
        retained,
    };
    // A window in the middle of a long job: there is more, and `next` is where
    // this one ended.
    assert_eq!(next_job_offset(&slice(0, 16, 40, 0, 40)), Some(16));
    // The window has taken everything still held: no further page.
    assert_eq!(next_job_offset(&slice(0, 40, 40, 0, 40)), None);
    // A ring that dropped its front: the end of what is *held* is the end, even
    // though `produced` is past `to` - that part is gone, not waiting.
    assert_eq!(next_job_offset(&slice(992, 1000, 1000, 992, 8)), None);
    // And a window that stopped short of the retained tail still has a page.
    assert_eq!(next_job_offset(&slice(992, 996, 1000, 992, 8)), Some(996));
}

/// The rungs above the ordinary fold press harder, and the sliced one is reachable at any size: a history that fit one
/// summary call left the ordinary fold carrying its second half verbatim, which the smaller-tail rung halves and the
/// sliced rung drops, asked for by name.
#[test]
fn the_ladder_rungs_carry_less_verbatim_and_the_sliced_one_ignores_size() {
    // A history of forty 23k items, ~920k, under a 1M window.
    let per_item = vec![23_000u64; 40];
    let prefix = 20_000;
    let window = 1_000_000;
    let ordinary = letibot_turn::plan_fold(&per_item, prefix, window, 62_500)
        .expect("at the wall, the ordinary fold splits");
    let verbatim = |split: usize| per_item[split..].iter().sum::<u64>();
    let smaller = super::smaller_tail(&per_item, prefix, window, ordinary);
    assert!(
        verbatim(smaller) * 2 <= verbatim(ordinary) && smaller < per_item.len(),
        "the smaller tail carries at most half the ordinary fold's verbatim part: \
         {} of {}",
        verbatim(smaller),
        verbatim(ordinary)
    );

    assert_eq!(
        letibot_turn::plan_overrun(&per_item, prefix, window),
        letibot_turn::OverrunPlan::NotOverrun,
        "by size, the sliced fold is never reached here"
    );
    match letibot_turn::plan_cut(&per_item, prefix, window) {
        letibot_turn::OverrunPlan::Cut { cut, tail_from, .. } => {
            assert!(
                tail_from < per_item.len() && tail_from <= cut,
                "{tail_from} {cut}"
            );
        }
        other => panic!("asked by name, the sliced fold plans a cut: {other:?}"),
    }
}

/// A fold's own tail is not free, and it is counted BEFORE the summary turn rather than after it.
/// Lead 61 measured one: 3874 items kept verbatim and a 6935-character record took 984574 to 983066
/// of 1048576 - 1.5k freed for a full summary turn, against the 65536 the next turn needed, and the
/// fold that helped came only afterwards. The fixture is that shape: enough small rows that the
/// split lands before one huge tool result and keeps it.
#[test]
fn a_fold_whose_tail_sits_at_the_wall_is_passed_over_before_its_summary_turn() {
    let (window, headroom, prefix) = (1_048_576u64, 65_536u64, 15_000u64);
    let mut per_item = vec![3u64; 3_874];
    per_item.push(960_000);

    let split = letibot_turn::plan_fold(&per_item, prefix, window, headroom)
        .expect("the size calls for a fold");
    assert_eq!(
        split, 3_874,
        "halfway by tokens lands before the one big row"
    );
    let tail: u64 = per_item[split..].iter().sum();
    assert!(
        !super::fold_leaves_room(prefix, tail, window, headroom),
        "the fixture is the defect: {prefix} + {tail} verbatim is still at the {window} wall \
         once the record and the next turn's {headroom} are counted"
    );

    let chosen = super::fold_split_with_room(split, &per_item, prefix, window, headroom)
        .expect("a fold can make room");
    assert_eq!(
        chosen.split,
        per_item.len(),
        "one record over the whole history, and not one item carried verbatim"
    );
    assert_eq!(
        chosen.passed_over,
        Some(tail),
        "the line says what the size's own fold would have kept"
    );
    assert!(
        super::fold_leaves_room(prefix, 0, window, headroom),
        "and what runs leaves the next turn its room"
    );
    let said = chosen.said(per_item.len());
    assert!(
        said.contains("nothing is carried verbatim") && said.contains(&tail.to_string()),
        "the wall's own sentence says which fold ran and what was passed over: {said}"
    );
}

/// The fix presses no harder than it must: a fold whose tail does leave room runs as the size asked,
/// and one whose tail does not is halved before the verbatim part is given up altogether.
#[test]
fn a_fold_is_raised_only_when_its_tail_would_leave_the_wall_in_place() {
    let (window, headroom, prefix) = (1_048_576u64, 65_536u64, 15_000u64);
    // Forty-five equal items: the ordinary fold keeps half, which is room enough.
    let even = vec![23_000u64; 45];
    let split = letibot_turn::plan_fold(&even, prefix, window, headroom).expect("it folds");
    let chosen = super::fold_split_with_room(split, &even, prefix, window, headroom)
        .expect("the size's own fold");
    assert_eq!(chosen.split, split);
    assert_eq!(
        chosen.passed_over, None,
        "nothing is said about a fold that runs as asked"
    );

    // Two big rows after ten small ones: the ordinary fold keeps 960k verbatim, and halving that
    // is enough - not the whole-history record.
    let mut skewed = vec![3_000u64; 10];
    skewed.extend([480_000u64; 2]);
    let split = letibot_turn::plan_fold(&skewed, prefix, window, headroom).expect("it folds");
    assert!(!super::fold_leaves_room(
        prefix,
        skewed[split..].iter().sum::<u64>(),
        window,
        headroom
    ));
    let chosen = super::fold_split_with_room(split, &skewed, prefix, window, headroom)
        .expect("the smaller-tail rung makes room");
    assert!(
        chosen.split > split && chosen.split < skewed.len(),
        "one rung down: {} of {}",
        chosen.split,
        skewed.len()
    );
    assert_eq!(chosen.passed_over, Some(960_000));
}

/// The fold's re-read line divides the SERVER's count by the server's rate. The cold tokens are the
/// ledger's, and where the ledger counts another tokenizer they are 3.4x the server's, so the
/// seconds were 3.4x long; without the pair that converts them the count is said and no time.
#[test]
fn a_compaction_reread_is_the_servers_count_over_the_servers_rate() {
    let said = super::reread_said(224_400, Some((66_000, 2_000.0)));
    assert!(
        said.contains("~66000 tokens, ~33s at this door's measured 2000 tok/s prefill."),
        "{said}"
    );
    assert!(
        !said.contains("224400"),
        "the ledger's count is not divided by the rate: {said}"
    );
    // No pair, or a rate nobody measured: the count alone, which is true in any unit.
    for measured in [None, Some((66_000, 0.0))] {
        let alone = super::reread_said(224_400, measured);
        assert!(
            alone.contains("~224400 tokens of record and tail, cold"),
            "{alone}"
        );
        assert!(!alone.contains("tok/s"), "{alone}");
    }
    assert_eq!(
        super::reread_said(0, Some((0, 2_000.0))),
        "",
        "nothing cold, nothing said"
    );
}

/// A verbatim reseat is refused only when the conversation cannot be sent at all: the conversation was already that
/// size on the old prompt and a reseat changes it by the schema's difference, so keeping a turn's room is the
/// compaction's job before the next turn, reseated or not.
#[test]
fn a_verbatim_reseat_is_refused_only_over_the_window() {
    use crate::harness::{VerbatimFit, verbatim_fit};
    assert_eq!(verbatim_fit(500_000, 1_000_000, 214_420), VerbatimFit::Fits);
    assert_eq!(
        verbatim_fit(901_221, 1_000_000, 214_420),
        VerbatimFit::Tight,
        "under the window, short of a turn's room: reseat, and compaction makes the room"
    );
    assert_eq!(
        verbatim_fit(1_000_000, 1_000_000, 214_420),
        VerbatimFit::Over
    );
    assert_eq!(
        verbatim_fit(1_200_000, 1_000_000, 214_420),
        VerbatimFit::Over
    );
}

/// A fold whose estimate said its base fitted, and whose next round measured it at the wall, is one
/// warning under its own code - and it names the items the base spends its room on. Said ONCE: the
/// measurement has already moved the ladder, so a second count on a base nobody folded again must
/// not repeat it.
#[test]
fn a_fold_that_said_it_fitted_and_did_not_is_one_warning_naming_the_items() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("estimate-missed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = "s-estimate-missed".into();
    cfg.context_window = Some(1_000_000);
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let transcript = h.transcript_id().to_string();
    // A fold that said 400,000 of a 1,000,000 window: it fits, with the 62,500 reserve.
    let kept = vec![crate::wall::Kept {
        what: "`bash` sed -n '1,400p' tools/server/server-slot-sched.cpp".into(),
        tokens: 14_193,
    }];
    assert!(
        !h.cfg.wall.folded(
            crate::wall::Fold::Ordinary,
            &transcript,
            940_000,
            400_000,
            kept
        ),
        "the session was armed, so nothing was un-stuck"
    );
    // The provider counts 940,000 on the base those numbers describe.
    h.observe_wall(940_000);
    let said = |h: &Harness, code: &str| -> Vec<String> {
        h.hub
            .retained()
            .iter()
            .filter_map(|e| match &e.event {
                letibot_sessionlog::SessionEvent::Warning {
                    code: c, detail, ..
                } if c == code => Some(detail.clone()),
                _ => None,
            })
            .collect()
    };
    let missed = said(&h, "compaction_estimate_missed");
    assert_eq!(missed.len(), 1, "one row: {missed:?}");
    assert!(
        missed[0].contains("estimated at 400000 of 1000000")
            && missed[0].contains("the provider counted 940000"),
        "{}",
        missed[0]
    );
    assert!(
        missed[0]
            .contains("`bash` sed -n '1,400p' tools/server/server-slot-sched.cpp (14193 tokens)"),
        "the base's large items are named: {}",
        missed[0]
    );
    assert!(
        !missed[0].contains("`auto_compact`"),
        "and it is not the generic row: {}",
        missed[0]
    );
    // Once. The ladder is escalating now, and the same estimate is not news twice.
    h.observe_wall(950_000);
    assert_eq!(
        said(&h, "compaction_estimate_missed").len(),
        1,
        "one warning per fold"
    );
}
