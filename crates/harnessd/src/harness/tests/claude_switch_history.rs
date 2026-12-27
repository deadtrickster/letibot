//! A session that switches onto Claude Code carries its conversation into the first turn, and into
//! that turn only. `/models claude` flips the engine; Claude Code then opens a `claude -p` that has
//! never seen the rows before it, so the first turn says them. These tests drive the real switch,
//! the real turn and the real store, with the fixture's fake `claude` answering; nothing here
//! reaches the real Claude Code.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::{Choice, Engine, claude_id};
use crate::harness::claude_turn::carry;
use letibot_tools::mode::Mode;

/// A session of its own, in a box whose first `claude` on PATH is the fake. The fake logs every
/// line it is written beside itself, which is what "what Claude Code was told" is read from.
pub(super) fn a_seat(tag: &str) -> (OwnBox, std::path::PathBuf, Config) {
    let (own, bin) = a_box_with_claude(tag);
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.session_id = format!("s-carry-{tag}");
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    (own, bin, cfg)
}

/// Open the session, or reopen it after a restart: the same store, the same id, a harness that has
/// forgotten everything it held in memory. The previous one is dropped first: a session has one
/// writer, and the store refuses a second open while the first still holds its claim.
pub(super) fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    Harness::open(
        &parts,
        cfg.clone(),
        letibot_sessionlog::Hub::new(&cfg.session_id),
    )
    .expect("the session opens")
}

fn said(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn answered(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: vec![],
        truncated: false,
    }
}

fn worked(id: &str, name: &str, args: &str, out: &str) -> [TranscriptItem; 2] {
    [
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.into(),
            }],
            truncated: false,
        },
        TranscriptItem::ToolResult {
            call_id: id.into(),
            name: name.into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: out.into(),
            edits: vec![],
            origin: None,
            media: None,
            blobs: vec![],
            ran_ms: None,
            decision: None,
        },
    ]
}

/// The conversation the session had before anything in a test happened.
fn conversation_rows() -> Vec<TranscriptItem> {
    let mut rows = vec![
        said("why is the drawer cut off at the bottom?"),
        answered("I'll read the drawer's CSS."),
    ];
    rows.extend(worked(
        "c1",
        "read",
        "{\"path\":\"src/drawer.css\"}",
        "line 40: overflow: hidden",
    ));
    rows.push(answered("The rule at line 40 clips it."));
    rows
}

fn a_conversation(h: &mut Harness) {
    let rows = conversation_rows();
    h.session
        .append_items(&h.engine, &rows, &mut letibot_turn::events::NullSink)
        .expect("the old rows append");
}

/// Put `items` in the session's transcript, the way a turn's persist does: `Session::append_items`
/// holds rows in memory only, so a conversation that is to survive a daemon stop has to be written.
fn write_rows(cfg: &Config, items: &[TranscriptItem]) {
    let store = letibot_tokencore::Store::open(
        cfg.store
            .as_ref()
            .expect("a seat here has a store to hold the carry"),
    )
    .expect("the store opens");
    let transcript = store
        .current_transcript_id(&cfg.session_id)
        .expect("the transcript is readable")
        .expect("the open wrote this session's transcript");
    let prefix_id = store
        .transcript_prefix_id(&transcript)
        .expect("readable")
        .expect("a transcript has a prefix");
    let (prefix_tokens, h_init) = store
        .get_stable_prefix(&prefix_id)
        .expect("the prefix is readable");
    let tokens: Vec<u32> = vec![7, 8, 9];
    let mut h = h_init;
    let start = store.item_count(&transcript).expect("its rows count");
    for (i, item) in items.iter().enumerate() {
        let seq = start + i as u32;
        h = letibot_tokencore::ledger::chain(&h, &tokens);
        let row = letibot_tokencore::ledger::LedgerRow {
            item_id: format!("{transcript}.{seq}"),
            tok_offset: (prefix_tokens.len() + seq as usize * tokens.len()) as u32,
            tok_len: tokens.len() as u32,
            h_k: h,
        };
        store
            .append_item(&transcript, seq, item, &row, &tokens)
            .expect("the row is appended");
    }
}

/// Say the words and let the fake answer one turn.
pub(super) fn turn(h: &mut Harness, words: &str) -> Reply {
    h.session
        .append_items(
            &h.engine,
            &[said(words)],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the words append");
    h.claude_rounds().expect("the fake answers the turn")
}

/// Everything the fake was written, one entry per message, oldest first, with the text blocks
/// joined so a test reads what Claude Code read. The `initialize` handshake and the other control
/// lines are not words and are left out.
fn what_claude_was_told(bin: &std::path::Path) -> Vec<String> {
    let raw = std::fs::read_to_string(bin.join("stdin")).expect("the fake logged its stdin");
    raw.lines()
        .filter_map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).expect("a stream-json line");
            (v["type"] == "user").then(|| {
                v["message"]["content"]
                    .as_array()
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|b| b["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            })
        })
        .collect()
}

/// What the session's own row says about the carry: the fact that survives a daemon stop. `None`
/// is nothing owed; an error means the row is not there to be written.
fn carry_row(cfg: &Config) -> Option<i64> {
    let store = letibot_tokencore::Store::open(
        cfg.store
            .as_ref()
            .expect("a seat here has a store to hold the carry"),
    )
    .expect("the store opens");
    store
        .claude_carry_at(&cfg.session_id)
        .unwrap_or_else(|why| panic!("the carry is not readable for {}: {why}", cfg.session_id))
}

pub(super) fn switch(h: &mut Harness) -> Vec<String> {
    let reply = h.run_on_claude(
        Choice::parse("claude").expect("`claude` is a choice"),
        None,
        Vec::new(),
    );
    assert!(reply.ok, "{:?}", reply.lines);
    reply.lines
}

/// The switch, then the turn that pays for it: the block is in the first message and nowhere else.
#[test]
fn the_first_turn_after_the_switch_carries_the_conversation_once() {
    let (own, bin, cfg) = a_seat("first-turn");
    let mut h = open(&cfg);
    a_conversation(&mut h);

    let lines = switch(&mut h);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("the conversation so far goes with the first turn")),
        "the switch says what it will do: {lines:?}"
    );
    assert!(
        carry_row(&cfg).is_some(),
        "the switch wrote into the session's row that the conversation is owed"
    );

    turn(&mut h, "so change it");
    let told = what_claude_was_told(&bin);
    assert_eq!(told.len(), 1, "one message for one turn: {told:?}");
    let first = &told[0];
    assert!(first.contains(carry::HEAD), "{first}");
    assert!(
        first.contains("operator: why is the drawer cut off at the bottom?"),
        "{first}"
    );
    assert!(
        first.contains("assistant: I'll read the drawer's CSS."),
        "{first}"
    );
    assert!(
        first.contains("- called `read` {\"path\":\"src/drawer.css\"} -> ok: line 40"),
        "{first}"
    );
    // The words of this turn are their own block, after the carried conversation.
    assert!(first.ends_with("so change it"), "{first}");
    let carried = first
        .split_once(carry::FOOT)
        .map(|(before, _)| before.to_string())
        .unwrap_or_else(|| panic!("the block says where it ends: {first}"));
    assert!(
        !carried.contains("so change it"),
        "what this turn is saying is not carried as what was already said: {first}"
    );

    // The second turn of the same switch says nothing about the past: Claude Code has its own
    // transcript of the turn it just answered.
    turn(&mut h, "and rebuild");
    let told = what_claude_was_told(&bin);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        !told[1].contains(carry::HEAD),
        "one carry per switch: {}",
        told[1]
    );
    assert_eq!(told[1], "and rebuild");

    assert_eq!(
        carry_row(&cfg),
        None,
        "the row says nothing is owed once it has been said"
    );
    drop(h);
    drop(own);
}

/// The switch and the turn are two moments, and a daemon restart can land between them: the row is
/// what keeps the promise, and what keeps it once.
#[test]
fn a_restart_between_the_switch_and_its_turn_carries_once_and_no_more() {
    let (own, bin, cfg) = a_seat("restart");
    let mut h = open(&cfg);
    a_conversation(&mut h);
    switch(&mut h);
    // The rows a real turn would have left in the transcript. They are written after the switch and
    // before the stop, which is the order a switch made at the end of a turn has.
    write_rows(&cfg, &conversation_rows());
    assert!(
        carry_row(&cfg).is_some(),
        "the switch wrote into the session's row that the conversation is owed"
    );
    // The daemon stops here: the harness is gone, its memory with it, the store is all that is left.
    drop(h);
    crate::harness::claude_turn::release(&cfg.session_id);

    let mut h = open(&cfg);
    assert!(
        carry_row(&cfg).is_some(),
        "the reopen did not clear the row that owes the conversation"
    );
    assert!(
        h.items()
            .iter()
            .any(|i| matches!(i, TranscriptItem::User { .. })),
        "the reopen read the conversation back: {:?}",
        h.items()
    );
    assert_eq!(
        h.config().engine,
        Engine::Letibot,
        "this restart came back on letibot's engine and the switch is still owed"
    );
    // The row restored with the session: the switch is back, so the engine is.
    let _ = h.restore_provider_choice();
    turn(&mut h, "where were we");
    let told = what_claude_was_told(&bin);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("operator: why is the drawer cut off at the bottom?"),
        "a restart does not lose the carry (claude session {:?}): {}",
        h.config().claude.session,
        told[0]
    );

    turn(&mut h, "still there?");
    let told = what_claude_was_told(&bin);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        !told[1].contains(carry::HEAD),
        "a restart does not earn a second carry: {}",
        told[1]
    );
    drop(h);
    drop(own);
}

/// A Claude Code transcript under the id this session launches with means the engine already holds
/// the conversation. It never gets the block, and the switch says so instead of promising it.
#[test]
fn a_resumed_claude_transcript_is_never_given_the_block() {
    let (own, bin, cfg) = a_seat("resumed");
    let id = claude_id(&cfg.session_id);
    let project = own
        .workspace()
        .join("home/.claude/projects/-workspace-claude-carry");
    std::fs::create_dir_all(&project).expect("Claude Code's own project directory");
    std::fs::write(
        project.join(format!("{id}.jsonl")),
        "{\"type\":\"user\",\"sessionId\":\"x\"}\n",
    )
    .expect("Claude Code's own transcript");

    let mut h = open(&cfg);
    a_conversation(&mut h);
    let lines = switch(&mut h);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("already holds the conversation")),
        "the switch says it is a resume: {lines:?}"
    );
    turn(&mut h, "carry on");
    let told = what_claude_was_told(&bin);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        !told[0].contains(carry::HEAD),
        "a resumed transcript is never told its own conversation: {}",
        told[0]
    );
    assert_eq!(told[0], "carry on");
    drop(h);
    drop(own);
}

/// What Claude Code said is in the session's rows, so the trip back carries it: a session that
/// moves onto the engine a second time is told its own Claude Code answers with everything else.
#[test]
fn the_answers_claude_code_gave_are_carried_back_the_other_way() {
    let (own, bin, cfg) = a_seat("back-again");
    let mut h = open(&cfg);
    switch(&mut h);
    turn(&mut h, "first turn on the engine");
    assert!(
        h.items()
            .iter()
            .any(|i| matches!(i, TranscriptItem::Assistant { text, .. }
            if text == "FAKE-CLAUDE-ANSWER")),
        "Claude Code's answer is one of this session's rows: {:?}",
        h.items()
    );

    // Back to a letibot door (the rows are what that direction reads), then onto Claude again.
    h.config_mut().engine = Engine::Letibot;
    crate::harness::claude_turn::release(&cfg.session_id);
    h.session
        .append_items(
            &h.engine,
            &[answered("the answer letibot gave in between")],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the letibot answer appends");
    switch(&mut h);
    turn(&mut h, "back on Claude Code");

    let told = what_claude_was_told(&bin);
    let last = told.last().expect("the turn was written");
    assert!(last.contains(carry::HEAD), "{last}");
    assert!(
        last.contains("assistant: FAKE-CLAUDE-ANSWER"),
        "the second switch carries what Claude Code itself said: {last}"
    );
    assert!(
        last.contains("assistant: the answer letibot gave in between"),
        "{last}"
    );
    drop(h);
    drop(own);
}

/// A conversation past the budget arrives as the session's own shape: the fold's record and the
/// rows since it, with the rows the record stands in for left out.
#[test]
fn a_long_conversation_arrives_as_the_record_and_its_tail() {
    let (own, bin, cfg) = a_seat("over-budget");
    let mut h = open(&cfg);
    let mut rows = Vec::new();
    for i in 0..60 {
        rows.push(said(&format!(
            "the {i}th long question: {}",
            "q".repeat(2_000)
        )));
    }
    rows.push(TranscriptItem::System {
        text: "Earlier conversation is replaced by this summary (full history: `transcript` tool).\
               \n\n## Objective\n- ship the drawer fix"
            .into(),
        origin: letibot_transcript::SystemOrigin::Update,
    });
    rows.push(answered("the answer after the fold"));
    h.session
        .append_items(&h.engine, &rows, &mut letibot_turn::events::NullSink)
        .expect("the long history appends");

    switch(&mut h);
    turn(&mut h, "go on from the summary");
    let told = what_claude_was_told(&bin);
    let first = told.first().expect("the turn was written");
    assert!(
        first.contains("## Objective\n- ship the drawer fix"),
        "{first}"
    );
    assert!(
        first.contains("assistant: the answer after the fold"),
        "{first}"
    );
    assert!(
        !first.contains("the 0th long question"),
        "the rows the record stands in for are not repeated"
    );
    assert!(
        first.chars().count() <= carry::BUDGET_CHARS + 4_000,
        "the block stayed inside its budget: {} characters",
        first.chars().count()
    );
    drop(h);
    drop(own);
}

/// `/models claude:opus5.5` is the colon form: the engine moves and Claude Code is given the id the
/// friendly name spells, under the one word the picker lists. A model Claude Code has not is refused
/// by name, with the names it takes, and the engine does not move.
#[test]
fn the_colon_form_switches_the_engine_and_an_unknown_model_is_refused_by_name() {
    let (_own, _bin, cfg) = a_seat("colon-form");
    let mut h = open(&cfg);

    let reply = h.apply_models_line("claude:opus5.5", None, None, false, None, None);
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(h.config().engine, Engine::Claude);
    assert_eq!(h.config().claude.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(h.config().claude.name(), "claude/opus5.5");

    let refused = h.apply_models_line("claude", Some("gpt5"), None, false, None, None);
    assert!(!refused.ok, "{:?}", refused.lines);
    let said = refused.lines.join("\n");
    assert!(
        said.contains("`gpt5`") && said.contains("`claude/opus5.5`"),
        "{said}"
    );
    assert_eq!(h.config().claude.name(), "claude/opus5.5", "nothing moved");
}

/// A resumed session's `model` row is the word a picker lists, with the session beside it as a
/// detail; another model for it keeps the conversation it resumes.
#[test]
fn a_resumed_sessions_model_row_has_no_uuid_and_a_new_model_keeps_the_session() {
    const ID: &str = "811f8160-b7eb-4a53-b24e-2d043d017698";
    let (_own, _bin, cfg) = a_seat("shown-word");
    let mut h = open(&cfg);
    let reply = h.apply_a_models_line(&format!("models claude#{ID}"));
    assert!(reply.ok, "{:?}", reply.lines);
    let reply = h.apply_a_models_line("models claude/opus");
    assert!(reply.ok, "{:?}", reply.lines);
    assert_eq!(h.config().claude.name(), format!("claude/opus#{ID}"));

    let rows = h.config().settings("", false, &[]);
    let row = |key: &str| rows.iter().find(|r| r.key == key).expect("the row");
    let model = row("model");
    assert_eq!(model.value, "claude/opus");
    assert!(model.source.contains(ID), "{}", model.source);
    let at = model.choices.iter().position(|c| c == "claude/opus");
    let labels = row(letibot_sessionlog::protocol::MODEL_LABELS_KEY);
    assert_eq!(labels.choices[at.expect("listed")], "Claude Code · opus");
}

/// `max_turns=` is this session's cap: it reaches `claude -p`, survives a restart, ends a turn with
/// the row that names it, and `/retry` then goes on with a prompt of its own.
#[test]
fn a_turn_cap_reaches_claude_survives_a_restart_and_retry_continues() {
    let (own, bin, cfg) = a_seat("turn-cap");
    let mut h = open(&cfg);
    let reply = h.apply_a_models_line("models claude:opus5.5 max_turns=7");
    assert!(reply.ok, "{:?}", reply.lines);
    drop(h);

    let mut h = open(&cfg);
    h.restore_provider_choice();
    assert_eq!(h.config().claude_max_turns, Some(7));

    h.submit_operator("FAKE-CAP please")
        .expect("a capped turn is a turn");
    let argv = std::fs::read_to_string(bin.join("argv")).expect("the fake logged its argv");
    assert!(argv.contains("--max-turns 7"), "{argv}");
    let rows = h.hub.warnings();
    assert!(
        rows.iter()
            .any(|w| w.detail == "Claude Code stopped at its turn cap (7); /retry continues"),
        "{rows:?}"
    );
    assert!(h.has_failed_turn(), "`/retry` is offered");
    h.retry_failed_turn().expect("the turn goes on");
    let told = std::fs::read_to_string(bin.join("stdin")).expect("the fake logged its stdin");
    assert!(told.contains(crate::harness::claude_turn::GO_ON), "{told}");
    assert!(
        !h.has_failed_turn(),
        "a finished turn leaves nothing to retry"
    );

    let lifted = h.apply_a_models_line("models claude max_turns=none");
    assert!(lifted.ok, "{:?}", lifted.lines);
    assert_eq!(h.config().claude_max_turns, None);
    drop(h);
    drop(own);
}
