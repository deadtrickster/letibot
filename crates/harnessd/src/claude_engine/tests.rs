use super::*;
use letibot_transcript::ToolOutcome;

const READ_BASH: &str = include_str!("fixtures/read-bash-answer.jsonl");
const THINK_ASK: &str = include_str!("fixtures/think-ask-fail.jsonl");
/// The real CLI (2.1.358), recorded on 2026-12-27 in a scratch folder under the engine's own
/// flags: three `touch` calls are asked about, and the third again is not, because the session rule
/// the host sent took. The scratch path is replaced by `/scratch/claude-g1`; every other byte is
/// the CLI's.
const REAL_ASKS: &str = include_str!("fixtures/can-use-tool.jsonl");
/// What the recording's host wrote, in order: the `initialize` request, the prompt, and an answer
/// per ask. The third answer is the engine's own "allow for this session".
const REAL_HOST: &str = include_str!("fixtures/can-use-tool.host.jsonl");
/// The CLI's answer to the `initialize` request: the real object with its long lists cut to their
/// first entries and the account left out.
const REAL_HANDSHAKE: &str = include_str!("fixtures/initialize-response.json");
const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/claude_engine/fixtures/fake-claude"
);
/// One real ask from an earlier recording (2026-12-27): a piped command, which the CLI asks about
/// with a `decision_reason_type` and the path it turns on.
const PIPED_ASK: &str = include_str!("fixtures/can-use-tool-piped-ask.json");
/// The session the recording ran under, on every line of it.
const REAL_SESSION: &str = "b67a1d66-5e5e-4907-b61b-ccadedf16d3d";

fn run(fixture: &str) -> Vec<Out> {
    let mut m = Mapper::new("0f0f0f0f-1111-2222-3333-444444444444");
    fixture.lines().flat_map(|l| m.line(l)).collect()
}

fn rows(out: &[Out]) -> Vec<&TranscriptItem> {
    out.iter()
        .filter_map(|o| match o {
            Out::Row(i) => Some(i),
            _ => None,
        })
        .collect()
}

/// A recorded turn: two calls and their results become rows paired by id, the answer is the
/// last row, the deltas stream on their own channels, and the result line closes the turn.
#[test]
fn a_recorded_turn_maps_to_calls_results_and_an_answer() {
    let out = run(READ_BASH);
    let rows = rows(&out);
    let shape: Vec<String> = rows
        .iter()
        .map(|i| match i {
            TranscriptItem::Assistant { tool_calls, .. } if !tool_calls.is_empty() => {
                format!("call:{}", tool_calls[0].name)
            }
            TranscriptItem::Assistant { text, .. } => format!("answer:{text}"),
            TranscriptItem::ToolResult { name, payload, .. } => format!("result:{name}:{payload}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            "call:Read".to_string(),
            "result:Read:1\thello\n2\t".to_string(),
            "call:Bash".to_string(),
            "result:Bash:hi".to_string(),
            "answer:`notes.txt` contains just \"hello\", and `echo hi` printed \"hi\".".to_string(),
        ]
    );
    let TranscriptItem::Assistant { tool_calls, .. } = rows[2] else {
        panic!("a call row")
    };
    let args: Value = serde_json::from_str(&tool_calls[0].arguments).unwrap();
    assert_eq!(args["command"], "echo hi");

    let text: String = out
        .iter()
        .filter_map(|o| match o {
            Out::Delta(DeltaTarget::Text, t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        text,
        "`notes.txt` contains just \"hello\", and `echo hi` printed \"hi\"."
    );
    assert!(
        out.iter()
            .any(|o| matches!(o, Out::Delta(DeltaTarget::ToolCall, _)))
    );
    let Some(Out::Finished(f)) = out.last() else {
        panic!("the result line ends the turn")
    };
    assert_eq!(f.subtype, "success");
    assert!(!f.is_error);
    assert_eq!(f.output_tokens, 177);
    assert_eq!(f.cache_read, 45619);
    assert!(f.cost_usd.unwrap() > 0.0);
}

/// Thinking is a reasoning row, an ask is an approval for the card, a refused call is a failed
/// result, and a subagent's own rows stay out of the main turn.
#[test]
fn thinking_asks_failures_and_subagents_map_apart() {
    let out = run(THINK_ASK);
    let main = rows(&out);
    assert!(
        matches!(main[0], TranscriptItem::Reasoning { text, .. } if text == "the user wants the file removed")
    );
    let thought: String = out
        .iter()
        .filter_map(|o| match o {
            Out::Delta(DeltaTarget::Reasoning, t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thought, "the user wants the file removed");

    let asks: Vec<&Out> = out
        .iter()
        .filter(|o| matches!(o, Out::Approval { .. }))
        .collect();
    assert_eq!(asks.len(), 1);
    let Out::Approval(a) = asks[0] else {
        unreachable!()
    };
    assert_eq!(
        (
            a.request_id.as_str(),
            a.tool.as_str(),
            a.tool_use_id.as_str()
        ),
        ("req-7", "Bash", "toolu_rm")
    );
    assert_eq!(a.input["command"], "rm old.txt");
    assert_eq!(a.suggestions[0]["destination"], "session");

    let failed = main.iter().find_map(|i| match i {
        TranscriptItem::ToolResult {
            call_id, outcome, ..
        } if call_id == "toolu_rm" => Some(outcome),
        _ => None,
    });
    assert!(matches!(failed, Some(ToolOutcome::Failed { .. })));

    // The Agent call's own result is the parent's row.
    assert!(main.iter().any(
        |i| matches!(i, TranscriptItem::ToolResult { name, payload, .. } if name == "Agent" && payload == "one file, old.txt")
    ));
    assert!(matches!(
        main.last(),
        Some(TranscriptItem::Assistant { text, .. }) if text == "I was not allowed to remove it."
    ));
}

/// The recorded round trip through the mapper: every answer the engine builds for the three asks
/// is the byte the recorder wrote and Claude Code took; the allowed calls ran, the deny reached the
/// model word for word as the call's failed result, and the third command again ran with no ask.
#[test]
fn a_real_can_use_tool_round_trip_replays_through_the_mapper() {
    let mut m = Mapper::new(REAL_SESSION);
    let mut asks = Vec::new();
    let mut main_rows = Vec::new();
    let mut finish = None;
    for line in REAL_ASKS.lines() {
        for out in m.line(line) {
            match out {
                Out::Approval(a) => asks.push(a),
                Out::Row(r) => main_rows.push(r),
                Out::Finished(f) => finish = Some(f),
                _ => {}
            }
        }
    }
    assert_eq!(asks.len(), 3, "the third command again is not asked about");
    let answered = |id: &str| -> &str {
        REAL_HOST
            .lines()
            .find(|l| {
                l.contains("control_response") && l.contains(&format!("\"request_id\":\"{id}\""))
            })
            .unwrap_or_else(|| panic!("the recorder answered {id}"))
    };
    let rung = |id: &str| Reply::Permission {
        option_id: id.into(),
        pattern: None,
        note: None,
        bounded: false,
    };
    assert_eq!(
        asks[0].answer_line(&rung("allow_once")),
        answered(&asks[0].request_id),
        "allow once, byte for byte"
    );
    assert_eq!(
        asks[1].answer_line(&rung("reject_once")),
        answered(&asks[1].request_id),
        "deny, byte for byte"
    );
    assert_eq!(
        asks[2].answer_line(&rung("allow_session")),
        answered(&asks[2].request_id),
        "allow for this session, byte for byte"
    );

    let result_of = |call: &str| {
        main_rows.iter().find_map(|r| match r {
            TranscriptItem::ToolResult {
                call_id,
                outcome,
                payload,
                ..
            } if call_id == call => Some((outcome.clone(), payload.clone())),
            _ => None,
        })
    };
    let ran = result_of("toolu_012JTLrrLe7t3zN1y4ytnuD5").expect("the allowed call's result");
    assert!(matches!(ran.0, ToolOutcome::Ok));
    let denied = result_of("toolu_01R5kmi1ggYL65hRrjERHmCu").expect("the denied call's result");
    assert!(
        matches!(&denied.0, ToolOutcome::Failed { reason } if reason == "the operator denied it"),
        "{:?}",
        denied.0
    );
    assert_eq!(denied.1, "the operator denied it");
    // The third command again: run by the session rule, which the CLI says on the result's own
    // metadata, and no fourth ask.
    const AGAIN: &str = "toolu_01LH5DqiCz1bgFEAmoGuLWSg";
    assert!(matches!(result_of(AGAIN), Some((ToolOutcome::Ok, _))));
    assert!(
        REAL_ASKS.contains(&format!(
            "\"id\":\"{AGAIN}\",\"permission_decision\":{{\"decision\":\"accept\",\"source\":\"user_temporary\",\"reason_type\":\"rule\"}}"
        )),
        "the CLI let the call through by the rule"
    );
    assert!(asks.iter().all(|a| a.tool_use_id != AGAIN));
    let f = finish.expect("the result line ends the turn");
    assert_eq!(f.subtype, "success");
    assert!(!f.is_error);
    assert_eq!(f.text, "G1-DONE");
}

/// "Allow for this session" sends the CLI's own rule, alone and at the session's scope, and the
/// real CLI honours it: the same command again ran with no ask (`reason_type: rule` on its result).
/// The CLI suggests that rule for `localSettings`, beside a directory grant and a mode change; a
/// recording that echoed all three whole wrote `.claude/settings.local.json` into the worktree,
/// moved the session to `acceptEdits`, and was still asked about the next call. One limit, read
/// from the same recordings: the rule is the whole command, and the CLI matches a piped command's
/// subcommands one by one, so `echo … | tee …` is asked about again even with it.
#[test]
fn allow_for_this_session_sends_the_rules_alone_at_the_sessions_scope() {
    let mut m = Mapper::new(REAL_SESSION);
    let ask = REAL_ASKS
        .lines()
        .flat_map(|l| m.line(l))
        .filter_map(|o| match o {
            Out::Approval(a) => Some(a),
            _ => None,
        })
        .nth(2)
        .expect("the third ask");
    assert_eq!(
        ask.suggestions[0]["destination"], "localSettings",
        "what the real CLI suggests"
    );
    let line = ask.answer_line(&Reply::Permission {
        option_id: "allow_session".into(),
        pattern: None,
        note: None,
        bounded: false,
    });
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["response"]["response"]["behavior"], "allow");
    assert_eq!(
        v["response"]["response"]["updatedInput"]["command"],
        "touch g1-session.txt"
    );
    assert_eq!(
        v["response"]["response"]["updatedPermissions"],
        json!([{
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "touch g1-session.txt"}],
            "behavior": "allow",
            "destination": "session",
        }])
    );
    for wider in ["localSettings", "addDirectories", "setMode", "acceptEdits"] {
        assert!(!line.contains(wider), "{line}");
    }
    let recorded = REAL_HOST
        .lines()
        .find(|l| l.contains(&ask.request_id))
        .expect("the recorder answered it");
    assert_eq!(
        line, recorded,
        "what the CLI took is what the engine writes"
    );
    // Nothing to make a rule of (an ask whose suggestions are only a mode and a directory) is an
    // allow once: the rung never invents a rule, and never moves the mode.
    let bare = Ask {
        suggestions: json!([{"type": "setMode", "mode": "acceptEdits", "destination": "session"}]),
        ..ask.clone()
    };
    let bare: Value = serde_json::from_str(&bare.answer_line(&Reply::Permission {
        option_id: "allow_session".into(),
        pattern: None,
        note: None,
        bounded: false,
    }))
    .unwrap();
    assert_eq!(bare["response"]["response"]["behavior"], "allow");
    assert!(
        bare["response"]["response"]
            .get("updatedPermissions")
            .is_none()
    );
}

/// The SDK's handshake: the line the engine writes, the recorded answer (no ask pending on a fresh
/// session), the asks a reconnect leaves pending, and nothing made of any other answer.
#[test]
fn the_handshakes_answer_is_read_and_its_pending_asks_are_asked_again() {
    let request: Value = serde_json::from_str(&initialize_line(INITIALIZE_ID)).unwrap();
    assert_eq!(request["request"]["subtype"], "initialize");
    assert_eq!(request["request"]["hooks"], json!({}));
    let mut m = Mapper::new(REAL_SESSION);
    assert_eq!(
        m.line(REAL_HANDSHAKE),
        vec![Out::Handshake {
            pending: Vec::new()
        }]
    );
    let mut again: Value = serde_json::from_str(REAL_HANDSHAKE).unwrap();
    again["response"]["response"]["pending_permission_requests"] = json!([{
        "request_id": "req-9",
        "request": {"subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "toolu_9",
                    "input": {"command": "echo again"}, "description": "Echo again",
                    "permission_suggestions": null},
    }]);
    let outs = m.line(&again.to_string());
    let [Out::Handshake { pending }] = outs.as_slice() else {
        panic!("the handshake and nothing else: {outs:?}")
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].request_id, "req-9");
    assert_eq!(pending[0].input["command"], "echo again");
    let ack = r#"{"type":"control_response","response":{"subtype":"success","request_id":"letibot-int-1","response":{"commands":[]}}}"#;
    assert!(
        m.line(ack).is_empty(),
        "an answer to an interrupt is not a handshake"
    );
}

/// A process reads the handshake before anything else: the fake answers every control request, and
/// the first line it logged is the `initialize`.
#[test]
fn the_handshake_is_the_first_line_a_process_reads() {
    let dir = std::env::temp_dir().join(format!("claude-engine-handshake-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the fake's directory");
    let program = dir.join("claude");
    letibot_tools::testing::copy_exec(&program, std::path::Path::new(FAKE));
    let launch = Launch {
        claude_id: "00000000-0000-0000-0000-000000000001".into(),
        resume: false,
        transcript: None,
        mode: "default".into(),
        model: None,
        effort: None,
        deny: Vec::new(),
        extra: Vec::new(),
        rm_guard: None,
        session: "s-handshake".into(),
        room_name: None,
        home: None,
        max_turns: None,
    };
    let ring: Ring = Arc::new(|| {});
    let say: Say = Arc::new(|_| {});
    // The guard for a file this thread has just copied: a fork another test thread made while the
    // copy was open holds its write descriptor until that fork's own exec, and the exec of it is
    // `ETXTBSY` in that window. `Proc::start` fails before it forks, so a retry starts nothing twice.
    let proc = letibot_tools::testing::start_exec(|| {
        Proc::start(
            &program,
            &dir,
            &launch,
            std::env::vars_os(),
            ring.clone(),
            say.clone(),
            Default::default(),
        )
    })
    .expect("the fake starts");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match proc.lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                proc.took_a_line();
                if line.contains("control_response") && line.contains(INITIALIZE_ID) {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => assert!(
                Instant::now() < deadline,
                "the fake never answered the handshake"
            ),
            Err(e) => panic!("the fake's stdout ended: {e}"),
        }
    }
    let stdin = std::fs::read_to_string(dir.join("stdin")).expect("the fake logs what it read");
    assert_eq!(
        stdin.lines().next(),
        Some(initialize_line(INITIALIZE_ID).as_str())
    );
    drop(proc);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_lines_written_to_claude_are_what_it_reads() {
    let u: Value = serde_json::from_str(&user_line("hi \"there\"")).unwrap();
    assert_eq!(u["message"]["content"][0]["text"], "hi \"there\"");
    let i: Value = serde_json::from_str(&interrupt_line("x1")).unwrap();
    assert_eq!(i["request"]["subtype"], "interrupt");
    let input = json!({"command": "ls"});
    let a: Value = serde_json::from_str(&approval_line("r1", true, &input, "")).unwrap();
    assert_eq!(a["response"]["response"]["updatedInput"], input);
    let d: Value = serde_json::from_str(&approval_line("r1", false, &input, "no")).unwrap();
    assert_eq!(d["response"]["response"]["behavior"], "deny");
    assert_eq!(d["response"]["request_id"], "r1");
}

#[test]
fn a_session_id_maps_to_one_stable_claude_id() {
    let u = "0F0F0F0F-1111-2222-3333-444444444444";
    assert_eq!(claude_id(u), u.to_ascii_lowercase());
    let a = claude_id("s-1796771920593962810");
    assert_eq!(a, claude_id("s-1796771920593962810"));
    assert_ne!(a, claude_id("s-1796771920593962811"));
    assert_eq!(a.len(), 36);
    assert_eq!(&a[14..15], "5");
    let launch = Launch {
        claude_id: a.clone(),
        resume: false,
        transcript: None,
        mode: "auto".into(),
        model: Some("opus".into()),
        effort: Some("xhigh".into()),
        deny: DENY.iter().map(|s| s.to_string()).collect(),
        extra: vec!["--x".into()],
        rm_guard: Some("/bin/harnessd --claude-rm-guard".into()),
        session: "s-1796771920593962810".into(),
        room_name: None,
        home: None,
        max_turns: Some(40),
    };
    let argv = launch.args();
    let pair = |k: &str, v: &str| argv.windows(2).any(|w| w[0] == k && w[1] == v);
    assert!(pair("--session-id", &a));
    assert!(pair("--permission-prompt-tool", "stdio"));
    assert!(pair("--permission-mode", "auto"));
    assert!(pair("--model", "opus"));
    assert!(pair("--effort", "xhigh"));
    assert!(pair("--max-turns", "40"));
    assert!(pair("--disallowedTools", "Bash(git push --force:*)"));
    assert!(argv.contains(&"Bash(* | sh)".to_string()));
    assert_eq!(argv.last().unwrap(), "--x");
    let settings: Value = argv
        .windows(2)
        .find(|w| w[0] == "--settings")
        .map(|w| serde_json::from_str(&w[1]).unwrap())
        .unwrap();
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "/bin/harnessd --claude-rm-guard"
    );
    let resumed = Launch {
        resume: true,
        ..launch
    };
    assert!(
        resumed
            .args()
            .windows(2)
            .any(|w| w[0] == "--resume" && w[1] == a)
    );
}

/// The session is the stored spelling's alone: what is shown and what a picker lists leave it out.
#[test]
fn a_resumed_choice_is_shown_by_its_model_and_never_by_its_session() {
    const ID: &str = "811f8160-b7eb-4a53-b24e-2d043d017698";
    for (stored, word, shown) in [
        (format!("claude#{ID}"), "claude", "Claude Code"),
        (
            format!("claude/opus5.5#{ID}"),
            "claude/opus5.5",
            "Claude Code · opus5.5",
        ),
    ] {
        let c = Choice::parse(&stored).expect("a choice");
        assert_eq!(c.name(), stored, "the stored word still resumes");
        assert_eq!(c.word(), word);
        assert_eq!(c.shown(), shown);
        assert_eq!(letibot_sessionlog::protocol::model_shown(&stored), shown);
    }
    for other in ["glm/glm-5.3", "local", "claude/claude-opus-5-5"] {
        assert_eq!(letibot_sessionlog::protocol::model_shown(other), other);
    }
}

/// Another door's model is not Claude Code's to refuse.
#[test]
fn only_claude_codes_own_words_are_refused_as_its_models() {
    for word in [
        "glm/glm-4.6",
        "deepseek/deepseek-flash",
        "local",
        "claude/opus5.5",
    ] {
        assert_eq!(Choice::refusal(word), None, "{word}");
    }
    assert!(Choice::refusal("claude:gpt5").is_some());
}

/// The cap travels as `--max-turns`, and no cap travels as no flag; a result on the cap is the one
/// the reaper must read as a stopped turn rather than a crash.
#[test]
fn a_cap_is_max_turns_and_no_cap_is_no_flag_and_the_cap_ends_a_turn() {
    let launch = Launch {
        claude_id: claude_id("s-cap"),
        resume: false,
        transcript: None,
        mode: "auto".into(),
        model: None,
        effort: None,
        deny: Vec::new(),
        extra: Vec::new(),
        rm_guard: None,
        session: "s-cap".into(),
        room_name: None,
        home: None,
        max_turns: None,
    };
    assert!(
        !launch.args().iter().any(|a| a == "--max-turns"),
        "no cap, no flag: {:?}",
        launch.args()
    );
    let capped = Launch {
        max_turns: Some(7),
        ..launch
    };
    assert!(
        capped
            .args()
            .windows(2)
            .any(|w| w[0] == "--max-turns" && w[1] == "7"),
        "{:?}",
        capped.args()
    );
    let mut f = Finish {
        subtype: MAX_TURNS.into(),
        is_error: true,
        ..Finish::default()
    };
    assert!(hit_the_cap(&f));
    f.subtype = "success".into();
    assert!(!hit_the_cap(&f));
}

/// `/models claude`, a model, and a terminal session handed over by its own id.
#[test]
fn a_choice_names_the_model_and_the_session_it_resumes() {
    assert_eq!(Choice::parse("claude"), Some(Choice::default()));
    let c = Choice::parse("claude/opus#053AD213-08E0-49AE-9DBA-CC3FE46A282F").unwrap();
    assert_eq!(c.model.as_deref(), Some("opus"));
    assert_eq!(
        c.session.as_deref(),
        Some("053ad213-08e0-49ae-9dba-cc3fe46a282f")
    );
    assert_eq!(Choice::parse(&c.name()), Some(c));
    assert_eq!(Choice::parse("deepseek/flash"), None);
    assert_eq!(Choice::parse("claude#../etc"), None);
    assert_eq!(Choice::parse("claudette"), None);
}

/// `/models claude:opus5.5` is the colon form, a friendly name is Claude Code's own id, and the
/// bare aliases and a full id go through as they are. The stored spelling is the friendly one, so
/// a picker's row and the session's `now` are one word.
#[test]
fn the_colon_form_and_friendly_names_resolve_to_claude_codes_ids() {
    let c = Choice::parse("claude:opus5.5").expect("the colon form");
    assert_eq!(c.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(c.name(), "claude/opus5.5");
    assert_eq!(
        Choice::parse(&c.name()),
        Some(c),
        "the slash form is the same choice"
    );
    for (typed, id) in [
        ("opus5.6", "claude-opus-5-6"),
        ("opus5.5", "claude-opus-5-5"),
        ("sonnet5.6", "claude-sonnet-5-6"),
        ("haiku5.5", "claude-haiku-5-5"),
        ("fable5.2", "claude-fable-5-2"),
        ("opus-4-1", "claude-opus-4-1"),
        ("opus", "opus"),
        ("sonnet", "sonnet"),
        ("haiku", "haiku"),
        ("fable", "fable"),
        ("sonnet[1m]", "sonnet[1m]"),
        ("claude-opus-4-1-20250805", "claude-opus-4-1-20250805"),
    ] {
        let c =
            Choice::parse(&format!("claude:{typed}")).unwrap_or_else(|| panic!("claude:{typed}"));
        assert_eq!(c.model.as_deref(), Some(id), "claude:{typed}");
        assert_eq!(
            Choice::parse(&format!("claude/{typed}")),
            Some(c.clone()),
            "the slash form still works"
        );
    }
    // A version the list lacks still resolves by its rule, and the full id spells the same model.
    assert_eq!(
        Choice::parse("claude/claude-opus-5-5").unwrap().name(),
        "claude/opus5.5"
    );
    let handed = Choice::parse("claude:opus5.5#053AD213-08E0-49AE-9DBA-CC3FE46A282F").unwrap();
    assert_eq!(handed.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(
        handed.session.as_deref(),
        Some("053ad213-08e0-49ae-9dba-cc3fe46a282f")
    );
}

/// A model nobody knows is refused by name, with the names that are taken; any other word is left
/// to the provider resolver, as before.
#[test]
fn an_unknown_claude_model_is_refused_by_name_with_the_list() {
    assert_eq!(Choice::parse("claude/gpt5"), None);
    let why = Choice::refusal("claude:gpt5").expect("the refusal");
    assert!(why.contains("`gpt5`"), "{why}");
    for name in [
        "claude/opus5.6",
        "claude/opus5.5",
        "claude/sonnet5.6",
        "claude/haiku5.5",
        "claude/fable5.2",
        "`opus`",
        "`claude-opus-5-5`",
    ] {
        assert!(why.contains(name), "{name} missing from: {why}");
    }
    assert_eq!(Choice::refusal("claude"), None);
    assert_eq!(Choice::refusal("claude/opus"), None);
    assert_eq!(Choice::refusal("claude#../etc"), None);
    assert_eq!(Choice::refusal("deepseek/flash"), None);
    assert_eq!(Choice::refusal("claudette"), None);
}

/// The picker's entries: Claude Code itself, then one per friendly name, each labelled and described.
#[test]
fn the_picker_entries_are_claude_and_one_per_friendly_name() {
    let entries = listed();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "claude",
            "claude/opus5.6",
            "claude/opus5.5",
            "claude/sonnet5.6",
            "claude/haiku5.5",
            "claude/fable5.2"
        ]
    );
    assert_eq!(entries[0].label, "Claude Code");
    assert_eq!(entries[1].label, "Claude Code · opus5.6");
    assert!(entries.iter().all(|e| e.facts == FACTS));
    for e in &entries {
        assert_eq!(
            Choice::parse(&e.name).map(|c| c.name()),
            Some(e.name.clone()),
            "{}",
            e.name
        );
    }
}

fn ask(tool: &str, input: Value) -> Ask {
    Ask {
        request_id: "req-7".into(),
        tool: tool.into(),
        input,
        tool_use_id: "toolu_1".into(),
        description: "Remove old.txt".into(),
        suggestions: json!([{"type": "addRules", "behavior": "allow", "destination": "session",
                              "rules": [{"toolName": "Bash", "ruleContent": "rm old.txt"}]}]),
        agent_id: None,
        decision_reason: None,
        title: None,
        blocked_path: None,
        answered: Vec::new(),
    }
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("letibot-ce-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn response(line: &str) -> Value {
    let v: Value = serde_json::from_str(line).unwrap();
    assert_eq!(v["type"], "control_response");
    assert_eq!(v["response"]["request_id"], "req-7");
    v["response"]["response"].clone()
}

/// A permission ask is a card with the ladder and a deadline that denies; each rung answers
/// Claude Code in its own words, and "allow for this session" carries its rule back.
#[test]
fn a_permission_ask_is_a_card_and_each_rung_answers_it() {
    let a = ask("Bash", json!({"command": "rm old.txt"}));
    let SessionEvent::DecisionRequested {
        req_id,
        kind,
        target,
        options,
        deadline,
        on_timeout,
        ..
    } = a.card()
    else {
        panic!("a card")
    };
    assert_eq!(req_id, "cc-req-7");
    assert_eq!(kind, "permission");
    assert_eq!(target, "rm old.txt");
    assert_eq!(options.len(), 3);
    assert_eq!(deadline, None, "an unanswered permission parks");
    assert_eq!(on_timeout, OnTimeout::Ask);

    let rung = |id: &str| {
        response(&a.answer_line(&Reply::Permission {
            option_id: id.into(),
            pattern: None,
            note: None,
            bounded: false,
        }))
    };
    let once = rung("allow_once");
    assert_eq!(once["behavior"], "allow");
    assert_eq!(once["updatedInput"]["command"], "rm old.txt");
    assert!(once.get("updatedPermissions").is_none());
    let session = rung("allow_session");
    assert_eq!(session["updatedPermissions"][0]["destination"], "session");
    assert_eq!(rung("reject_once")["behavior"], "deny");
}

/// `AskUserQuestion` waits for the person, and the chosen label comes back as its answer.
#[test]
fn a_question_waits_and_its_answer_fills_the_input() {
    let q = ask(
        "AskUserQuestion",
        json!({"questions": [{"question": "Which db?", "header": "db", "multiSelect": false,
                              "options": [{"label": "sqlite"}, {"label": "postgres"}]}]}),
    );
    let SessionEvent::DecisionRequested {
        kind,
        summary,
        choices,
        deadline,
        ..
    } = q.card()
    else {
        panic!("a card")
    };
    assert_eq!(kind, "question");
    assert_eq!(summary, "Which db?");
    assert_eq!(choices, vec!["sqlite".to_string(), "postgres".to_string()]);
    assert_eq!(deadline, None);
    let picked = response(&q.answer_line(&Reply::Question(
        letibot_sessionlog::question::QuestionAnswer {
            option: Some(1),
            ..Default::default()
        },
    )));
    assert_eq!(picked["behavior"], "allow");
    assert_eq!(picked["updatedInput"]["answers"]["Which db?"], "postgres");
    let abstained = response(&q.answer_line(&Reply::Question(
        letibot_sessionlog::question::QuestionAnswer {
            abstain: true,
            ..Default::default()
        },
    )));
    assert_eq!(abstained["behavior"], "deny");
}

/// In a set, a question left unanswered is said as such beside the others' answers, words that are
/// not the offered labels go as typed, and a set with no answer at all is a refusal.
#[test]
fn a_question_set_keeps_what_was_and_was_not_answered() {
    use letibot_sessionlog::question::QuestionAnswer;
    let set = || {
        ask(
            "AskUserQuestion",
            json!({"questions": [
                {"question": "Which db?", "options": [{"label": "sqlite"}, {"label": "postgres"}]},
                {"question": "Which checks?", "multiSelect": true,
                 "options": [{"label": "fmt"}, {"label": "lint"}]}]}),
        )
    };
    let no = || Reply::Question(QuestionAnswer::abstaining());
    let mut a = set();
    assert_eq!(a.req_id(), "cc-req-7");
    assert!(a.next_question(&no()));
    assert_eq!(a.req_id(), "cc-req-7-q2");
    let own = Reply::Question(QuestionAnswer::free("fmt, and the docs"));
    assert!(!a.next_question(&own), "the last answer settles the ask");
    let said = response(&a.answer_line(&own));
    assert_eq!(
        said["updatedInput"]["answers"],
        json!({"Which db?": NOT_ANSWERED, "Which checks?": "fmt, and the docs"})
    );
    let mut none = set();
    assert!(none.next_question(&no()));
    assert_eq!(response(&none.answer_line(&no()))["behavior"], "deny");
}

/// The three editing tools preview against the file on disk; a new file is one, a path outside the
/// folder keeps its full name, and any other tool draws nothing.
#[test]
fn an_editing_ask_previews_its_change() {
    let own = scratch("edits");
    std::fs::write(own.join("a.txt"), "one\ntwo\n").unwrap();
    let at = own.join("a.txt").display().to_string();
    let one = |tool: &str, input: Value| {
        let edits = ask(tool, input).edits(&own);
        assert_eq!(edits.len(), 1, "{tool}");
        edits.into_iter().next().unwrap()
    };
    let multi = one(
        "MultiEdit",
        json!({"file_path": at, "edits": [
            {"old_string": "one", "new_string": "1"},
            {"old_string": "two", "new_string": "2"}]}),
    );
    assert_eq!(
        (multi.before.as_str(), multi.after.as_str()),
        ("one\ntwo", "1\n2")
    );
    assert_eq!(multi.path, "a.txt");
    let whole = one("Write", json!({"file_path": at, "content": "new\n"}));
    assert_eq!(
        (whole.before.as_str(), whole.after.as_str()),
        ("one\ntwo", "new")
    );
    let made = own.join("sub/b.txt").display().to_string();
    for made in [
        one("Write", json!({"file_path": made, "content": "hi\n"})),
        one(
            "Edit",
            json!({"file_path": made, "old_string": "", "new_string": "hi\n"}),
        ),
    ] {
        assert!(made.created && made.after == "hi", "{made:?}");
    }
    let outside = own.with_extension("elsewhere").display().to_string();
    let named = one("Write", json!({"file_path": outside, "content": "x"}));
    assert_eq!(named.path, outside);
    assert!(ask("Bash", json!({"command": "ls"})).edits(&own).is_empty());
    let dir = json!({"file_path": own.display().to_string(), "content": "x"});
    assert!(ask("Write", dir).edits(&own).is_empty());
    std::fs::remove_dir_all(&own).unwrap();
}

/// Background work opens and settles by task id; a subagent's own shell is not the session's.
#[test]
fn background_tasks_open_and_settle() {
    let mut m = Mapper::new("x");
    let started =
        r#"{"type":"system","subtype":"task_started","task_id":"a1","is_backgrounded":true}"#;
    let inner =
        r#"{"type":"system","subtype":"task_started","task_id":"b1","owned_by_subagent":true}"#;
    let done =
        r#"{"type":"system","subtype":"task_notification","task_id":"a1","status":"completed"}"#;
    assert_eq!(
        m.line(started),
        vec![Out::Task {
            id: "a1".into(),
            open: true
        }]
    );
    assert!(m.line(inner).is_empty());
    let foreground =
        r#"{"type":"system","subtype":"task_started","task_id":"f1","is_backgrounded":false}"#;
    assert!(m.line(foreground).is_empty());
    assert_eq!(
        m.line(done),
        vec![Out::Task {
            id: "a1".into(),
            open: false
        }]
    );
    let agent_start = r#"{"type":"system","subtype":"task_started","task_id":"a2","task_type":"local_agent","tool_use_id":"toolu_9","is_backgrounded":true}"#;
    assert_eq!(
        m.line(agent_start),
        vec![Out::Task {
            id: "a2".into(),
            open: true
        }]
    );
    let agent = r#"{"type":"system","subtype":"task_notification","task_id":"a2","status":"completed","summary":"probe agent"}"#;
    assert_eq!(
        m.line(agent),
        vec![Out::Task {
            id: "a2".into(),
            open: false
        }]
    );
    let opened =
        r#"{"type":"stream_event","event":{"type":"message_start"},"parent_tool_use_id":null}"#;
    assert_eq!(m.line(opened), vec![Out::TurnOpened]);
}

/// The reaper never closes a turn, spares open background work, and closes a quiet idle process.
/// A long check is silent by nature: closing at half an hour ended a package's 43-minute check with
/// no news of it (2026-12-28), so the silence that means a wedged process is a long one.
#[test]
fn the_reaper_spares_turns_and_live_background_work() {
    let min = Duration::from_secs(60);
    assert_eq!(reap_verdict(true, 0, 60 * min), None);
    assert_eq!(reap_verdict(false, 0, 9 * min), None);
    assert_eq!(reap_verdict(false, 0, 10 * min), Some(Reap::Idle));
    assert_eq!(reap_verdict(false, 2, 20 * min), None);
    assert_eq!(reap_verdict(false, 2, 30 * min), None);
    assert_eq!(reap_verdict(false, 2, 3 * 60 * min), None);
    assert_eq!(reap_verdict(false, 2, 6 * 60 * min), Some(Reap::Silent));
}

/// The rm guard: inside the working folder passes; outside it, a home path, a climb out with
/// `..`, the folder itself and a path made at runtime are refused.
#[test]
fn the_rm_guard_keeps_removal_inside_the_working_folder() {
    let cwd = Path::new("/work/project");
    let home = Path::new("/home/alex");
    assert_eq!(rm_outside("rm -rf build target/debug", cwd, home), None);
    assert_eq!(rm_outside("cargo test && rm -f ./out.txt", cwd, home), None);
    assert_eq!(rm_outside("echo rm /etc/passwd", cwd, home), None);
    assert!(rm_outside("rm -rf /tmp/other", cwd, home).is_some());
    assert!(rm_outside("rm -rf ../sibling", cwd, home).is_some());
    assert!(rm_outside("ls; sudo rm -r ~/notes", cwd, home).is_some());
    assert!(rm_outside("rm -rf .", cwd, home).is_some());
    assert!(rm_outside("rm -rf \"$TARGET\"", cwd, home).is_some());
    assert!(rm_outside("FOO=1 /bin/rm /work/other/x", cwd, home).is_some());
}

/// The stream names its model and its real context window, from `init` and again from a `result`'s
/// `modelUsage`; the 1M Opus fixture reports 1,000,000 and the table answers when the CLI is older.
#[test]
fn the_stream_names_its_model_and_context_window() {
    let out = run(READ_BASH);
    let models: Vec<(&str, u64)> = out
        .iter()
        .filter_map(|o| match o {
            Out::Model { model, window } => Some((model.as_str(), *window)),
            _ => None,
        })
        .collect();
    assert_eq!(
        models,
        vec![
            ("claude-opus-5-6", 1_000_000),
            ("claude-opus-5-6", 1_000_000)
        ]
    );
    assert_eq!(model_window("claude-opus-5-6"), 1_000_000);
    assert_eq!(model_window("claude-sonnet-4-5[1m]"), 1_000_000);
    assert_eq!(model_window("claude-sonnet-4-5"), 200_000);
}

/// A resumed or forked transcript starts from history: its first cumulative total is the baseline,
/// so this daemon's delta is zero, and a fresh session counts its first total in full.
#[test]
fn spend_deltas_a_cumulative_total_from_its_first_baseline() {
    let mut resumed = Spend::new(true);
    assert_eq!(resumed.baseline(), None);
    assert_eq!(resumed.observe(12.34), (0, 12_340_000));
    assert_eq!(resumed.baseline(), Some(12.34));
    assert_eq!(resumed.observe(12.50), (160_000, 12_500_000));

    let mut fresh = Spend::new(false);
    assert_eq!(fresh.observe(0.25), (250_000, 250_000));
    assert_eq!(fresh.observe(0.30), (50_000, 300_000));
}

/// The switch wins over a `claude` that is on PATH.
#[test]
fn the_switch_turns_claude_code_off_whatever_is_on_the_path() {
    let bin = letibot_testenv::TempDir::new("letibot-claude-switch");
    let path = Some(bin.as_os_str());
    assert!(!available_given(false, path), "an empty folder has none");
    let fake = bin.join("claude");
    letibot_tools::testing::write_stub(&fake, "#!/bin/sh\nexit 1\n");
    assert!(available_given(false, path));
    assert!(!available_given(true, path));
    assert!(!available_given(false, None));
}

#[test]
fn a_tight_narrowed_or_placed_seat_never_reaches_claude_code() {
    let at = |depth, narrowed, here, point| {
        seat_refusal(Seat {
            depth,
            narrowed,
            here,
            point,
        })
    };
    let grandchild = at(2, false, true, "allow-all").expect("a child's child is tight");
    assert!(grandchild.contains("tight seat"), "{grandchild}");
    let narrowed = at(1, true, true, "allow-all").expect("narrowed access");
    assert!(narrowed.contains("narrowed"), "{narrowed}");
    let vm = at(0, false, false, "allow-all").expect("a VM's tools are not this box's");
    assert!(vm.contains("VM"), "{vm}");
    let asks = at(1, false, true, "writes allowed").expect("a person answers there");
    assert!(asks.contains("`writes allowed`"), "{asks}");
    // A root's own point is the operator's choice, and the engine's first slice took it as is.
    for point in [
        "automode",
        "automode-edits",
        "allow-all (this box, consented)",
    ] {
        let said = at(1, false, true, point);
        assert!(
            said.as_deref()
                .is_none_or(|w| w.contains("no `claude` on PATH")),
            "{point}: {said:?}"
        );
    }
    let root = at(0, false, true, "always-ask");
    assert!(
        root.as_deref()
            .is_none_or(|w| w.contains("no `claude` on PATH")),
        "{root:?}"
    );
}

/// Each approval point runs Claude Code at the mode that asks the same things; bypass only where a
/// VM is the boundary.
#[test]
fn a_letibot_point_maps_onto_a_claude_permission_mode() {
    use letibot_tools::mode::Mode;
    for (mode, want) in [
        (Mode::READ_ONLY, "plan"),
        (Mode::ALWAYS_ASK, "default"),
        (Mode::WRITES_ALLOWED, "acceptEdits"),
        (Mode::AUTO, "auto"),
        (Mode::AUTO_EDITS, "auto"),
        (Mode::ALLOW_ALL, "bypassPermissions"),
        (Mode::ALLOW_ALL_HERE, "auto"),
    ] {
        assert_eq!(permission_mode(&mode), want, "{}", mode.name);
    }
    let line: Value = serde_json::from_str(&set_mode_line("m1", "plan")).unwrap();
    assert_eq!(line["request"]["subtype"], json!("set_permission_mode"));
    assert_eq!(line["request"]["mode"], json!("plan"));
}

/// Claude Code takes an ask back with `control_cancel_request`: the mapper says so by the request's
/// id, which is the card's id without its prefix.
#[test]
fn a_cancelled_ask_is_a_withdrawal_of_its_request() {
    let mut m = Mapper::new("x");
    let ask = r#"{"type":"control_request","request_id":"req-7","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"toolu_1"}}"#;
    assert!(
        matches!(m.line(ask).as_slice(), [Out::Approval(a)] if a.request_id == "req-7"),
        "the ask"
    );
    assert_eq!(
        m.line(r#"{"type":"control_cancel_request","request_id":"req-7"}"#),
        vec![Out::Withdrawn("req-7".into())]
    );
    assert_eq!(card_id("req-7"), "cc-req-7", "the card the turn takes down");
    // A cancel for an id never seen is still said: the turn ignores one it holds no card for.
    assert_eq!(
        m.line(r#"{"type":"control_cancel_request","request_id":"req-none"}"#),
        vec![Out::Withdrawn("req-none".into())]
    );
}

/// An ask says why Claude Code asked (`decision_reason`, or its type) and the path it turns on; one
/// of Claude Code's own subagents' asks (`agent_id`) is that subagent's card, titled as the CLI
/// titled it, and never the main conversation's.
#[test]
fn a_subagents_ask_is_its_card_and_every_ask_says_why_claude_code_asked() {
    let mut m = Mapper::new(REAL_SESSION);
    let piped = m.line(PIPED_ASK);
    let [Out::Approval(piped)] = piped.as_slice() else {
        panic!("the recorded ask")
    };
    let SessionEvent::DecisionRequested {
        subagent,
        detail,
        target,
        ..
    } = piped.card()
    else {
        panic!("a card")
    };
    assert!(subagent.is_none(), "the main conversation's own ask");
    assert_eq!(target, "echo G1-SESSION | tee g1-session.txt");
    assert_eq!(
        detail,
        "Write G1-SESSION to a file\nClaude Code asked because: subcommandResults"
    );
    let agent = r#"{"type":"control_request","request_id":"req-8","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"toolu_2","agent_id":"agent-abc","title":"Look around","description":"List the folder","decision_reason":"auto mode paused after 3 blocks in a row","blocked_path":"/work/src/a.txt"}}"#;
    let agent = m.line(agent);
    let [Out::Approval(a)] = agent.as_slice() else {
        panic!("the subagent's ask")
    };
    let SessionEvent::DecisionRequested {
        req_id,
        subagent: who,
        detail,
        ..
    } = a.card()
    else {
        panic!("a card")
    };
    assert_eq!(req_id, "cc-req-8");
    let who = who.expect("the subagent's card");
    assert_eq!(who.handle, "agent-abc");
    assert_eq!(who.task, "Look around");
    assert_eq!(
        detail,
        "Look around\nList the folder\nClaude Code asked because: auto mode paused after 3 blocks in \
         a row\npath: /work/src/a.txt"
    );
}

/// The failure of a turn the process died under carries the child's last stderr lines; a line that
/// may hold a credential is dropped, and a plain diagnostic (a path, a session id) is kept.
#[test]
fn the_mid_turn_exit_carries_the_childs_last_stderr_lines_and_never_a_secret() {
    assert_eq!(
        mid_turn_exit(&[]),
        "`claude -p` exited in the middle of the turn"
    );
    let tail: Vec<String> = ["Error: unknown option '--nope'", "and then it stopped"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(
        mid_turn_exit(&tail),
        "`claude -p` exited in the middle of the turn; its last lines on stderr:\nError: unknown \
         option '--nope'\nand then it stopped"
    );
    for secret in [
        "ANTHROPIC_API_KEY=sk-ant-fake-never-shown",
        "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        "the oauth token was refreshed",
        "a4f9c2e7b1d8e3f6a0c5b9d2e7f4a1c8b3d6e9f0a2c5b7d1e4f6a8c0b3d9e1f4a7",
    ] {
        assert!(looks_secret(secret), "{secret}");
    }
    for plain in [
        "Error: unknown option '--nope'",
        "Not logged in \u{b7} Please run /login",
        "session 3e940de5-5946-4153-b424-88a2a9e43458 ended",
        "/home/dead/.cache/letibot/gc/lab2x1/s-1798374474043260666/tmp/spill/g1/run",
    ] {
        assert!(!looks_secret(plain), "{plain}");
    }
}

/// A process that dies under its turn leaves its last stderr lines with the process that read it,
/// and the line shaped like a key is not among them.
#[test]
fn a_process_that_dies_leaves_its_last_stderr_lines_sans_any_key() {
    let dir = std::env::temp_dir().join(format!("claude-engine-die-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the fake's directory");
    let program = dir.join("claude");
    letibot_tools::testing::copy_exec(&program, std::path::Path::new(FAKE));
    let launch = Launch {
        claude_id: "00000000-0000-0000-0000-000000000002".into(),
        resume: false,
        transcript: None,
        mode: "default".into(),
        model: None,
        effort: None,
        deny: Vec::new(),
        extra: Vec::new(),
        rm_guard: None,
        session: "s-die".into(),
        room_name: None,
        home: None,
        max_turns: None,
    };
    let ring: Ring = Arc::new(|| {});
    let say: Say = Arc::new(|_| {});
    // `start_exec`, as in the handshake test: the copied fake is busy to a sibling's fork.
    let mut proc = letibot_tools::testing::start_exec(|| {
        Proc::start(
            &program,
            &dir,
            &launch,
            std::env::vars_os(),
            ring.clone(),
            say.clone(),
            Default::default(),
        )
    })
    .expect("the fake starts");
    proc.write(&user_line("FAKE-DIE"))
        .expect("the words are written");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match proc.lines.recv_timeout(Duration::from_millis(200)) {
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                assert!(Instant::now() < deadline, "the fake never died")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(proc.wait_exit(Duration::from_secs(10)), "the fake is gone");
    assert_eq!(
        proc.stderr_tail(),
        vec!["Error: unknown option '--fake-die'".to_string()],
        "the diagnostic, and not the key-shaped line"
    );
    drop(proc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child inherits the daemon's environment without the variables that would bill something else
/// or run as another provider; a name that is not UTF-8 is not a billing variable and stays.
#[test]
fn a_child_inherits_the_environment_minus_the_billing_variables() {
    let mut inherited: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), "/usr/bin".into()),
        ("ANTHROPIC_API_KEY".into(), "sk-fake-not-a-key".into()),
        ("CLAUDE_CODE_OAUTH_TOKEN".into(), "tok-fake".into()),
        ("CLAUDE_CODE_USE_BEDROCK".into(), "1".into()),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        inherited.push((
            OsString::from_vec(vec![0xff, b'x']),
            OsString::from_vec(vec![0xfe]),
        ));
    }
    let kept = child_env(inherited);
    let names: Vec<String> = kept
        .keys()
        .map(|k| k.to_string_lossy().to_string())
        .collect();
    assert!(names.contains(&"PATH".to_string()), "{names:?}");
    for gone in BILLING_ENV {
        assert!(!names.iter().any(|n| n == gone), "{gone} stays: {names:?}");
    }
    assert_eq!(
        kept.get(std::ffi::OsStr::new("PATH")),
        Some(&OsString::from("/usr/bin"))
    );
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let odd = OsString::from_vec(vec![0xff, b'x']);
        assert!(kept.contains_key(&odd), "a name that is not UTF-8 is kept");
    }
}

/// A process started from an environment that carries a billing variable does not see it: what
/// the daemon's own environment goes through on its way to the child.
#[test]
fn a_process_started_with_a_billing_variable_in_its_inheritance_does_not_see_it() {
    let dir = std::env::temp_dir().join(format!("claude-engine-billing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the fake's directory");
    let program = dir.join("claude");
    letibot_tools::testing::copy_exec(&program, std::path::Path::new(FAKE));
    let launch = Launch {
        claude_id: "00000000-0000-0000-0000-000000000003".into(),
        resume: false,
        transcript: None,
        mode: "default".into(),
        model: None,
        effort: None,
        deny: Vec::new(),
        extra: Vec::new(),
        rm_guard: None,
        session: "s-billing".into(),
        room_name: None,
        home: None,
        max_turns: None,
    };
    // HOME is passed on purpose: other tests move the process's own under the env lock.
    let extra: [(OsString, OsString); 3] = [
        ("ANTHROPIC_API_KEY".into(), "sk-fake-not-a-key".into()),
        ("CLAUDE_CODE_OAUTH_TOKEN".into(), "tok-fake".into()),
        ("HOME".into(), "/home/fake-operator".into()),
    ];
    let ring: Ring = Arc::new(|| {});
    let say: Say = Arc::new(|_| {});
    // `start_exec`, as in the handshake test: the copied fake is busy to a sibling's fork.
    let proc = letibot_tools::testing::start_exec(|| {
        Proc::start(
            &program,
            &dir,
            &launch,
            std::env::vars_os().chain(extra.clone()),
            ring.clone(),
            say.clone(),
            Default::default(),
        )
    })
    .expect("the fake starts");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match proc.lines.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                proc.took_a_line();
                if line.contains("control_response") && line.contains(INITIALIZE_ID) {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => assert!(
                Instant::now() < deadline,
                "the fake never answered the handshake"
            ),
            Err(e) => panic!("the fake's stdout ended: {e}"),
        }
    }
    let env = std::fs::read_to_string(dir.join("env")).expect("the fake logs what it saw");
    assert!(env.contains("ANTHROPIC_API_KEY=unset\n"), "{env}");
    assert!(env.contains("CLAUDE_CODE_OAUTH_TOKEN=unset\n"), "{env}");
    assert!(
        env.contains("HOME=/home/fake-operator\n"),
        "everything else is inherited: {env}"
    );
    drop(proc);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The real CLI's lines (2.1.358) when the API refuses it, from a local stub: two retries and the
/// `result` of a 429, the same of a 529, and the `result` of a run with no login.
const REFUSED: &str = include_str!("fixtures/api-refused.jsonl");

fn finished(outs: &[Out]) -> Finish {
    match outs.last() {
        Some(Out::Finished(f)) => f.clone(),
        other => panic!("{other:?}"),
    }
}

/// The real lines of a refused request: the retries with their count and class, and the `result`
/// a limit only for the 429. No login is its own class and no limit.
#[test]
fn a_refused_request_is_read_off_the_real_lines() {
    let mut m = Mapper::new("x");
    let mut retries = Vec::new();
    let mut ends = Vec::new();
    for line in REFUSED.lines() {
        for out in m.line(line) {
            match out {
                Out::Retrying(r) => retries.push(r),
                Out::Finished(f) => ends.push(f),
                other => panic!("{other:?}"),
            }
        }
    }
    let said: Vec<_> = retries
        .iter()
        .map(|r| {
            let error = r.error.as_str();
            (r.attempt, r.max_retries, r.status, error, r.is_limit())
        })
        .collect();
    assert_eq!(
        said,
        [
            (1, 2, Some(429), "rate_limit", true),
            (2, 2, Some(429), "rate_limit", true),
            (1, 2, Some(529), "overloaded", false),
            (2, 2, Some(529), "overloaded", false),
        ]
    );
    let said: Vec<_> = ends
        .iter()
        .map(|f| {
            (
                f.api_error.as_deref(),
                f.api_error_status,
                f.limit.is_some(),
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            (Some("rate_limit_error"), Some(429), true),
            (Some("overloaded_error"), Some(529), false),
            (Some("no_credential"), None, false),
        ]
    );
}

/// A retry that waits out the account's usage limit names it and its reset (seconds on the wire),
/// and the turn that fails on it ends with that reset. A turn that got through ends with none.
#[test]
fn a_usage_limit_waited_out_is_the_failed_turns_and_not_the_one_that_got_through() {
    let waits = r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":60000,"error_status":429,"error":"rate_limit","rate_limit_type":"seven_day","resets_at":1798401600}"#;
    let limit = Limit {
        detail: "seven_day limit".into(),
        reset_ms: Some(1_798_401_600_000),
    };
    let mut m = Mapper::new("x");
    match m.line(waits).as_slice() {
        [Out::Retrying(r)] => assert_eq!(r.limit(), limit),
        other => panic!("{other:?}"),
    }
    let failed = r#"{"type":"result","subtype":"success","is_error":true,"result":"no","api_error_type":"rate_limit_error","api_error_status":429}"#;
    assert_eq!(finished(&m.line(failed)).limit, Some(limit));
    m.line(waits);
    let through = r#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#;
    assert_eq!(finished(&m.line(through)).limit, None);
    m.line(waits);
    let other = r#"{"type":"result","subtype":"success","is_error":true,"result":"no","api_error_type":"overloaded_error","api_error_status":529}"#;
    assert_eq!(finished(&m.line(other)).limit, None);
}

/// A `rate_limit_event` is a limit only when its top-level status is `rejected` and no paid usage
/// carries on: a warning, or one rejected window, refuses nothing.
#[test]
fn a_rate_limit_event_is_a_limit_only_when_requests_are_refused() {
    let mut m = Mapper::new(REAL_SESSION);
    let open = REAL_ASKS
        .lines()
        .find(|l| l.contains("\"rate_limit_event\""))
        .expect("the recording says its usage");
    assert!(m.line(open).is_empty(), "{open}");
    let event = |info: &str| format!(r#"{{"type":"rate_limit_event","rate_limit_info":{info}}}"#);
    for info in [
        r#"{"status":"allowed_warning","resetsAt":1798401600,"rateLimitType":"seven_day"}"#,
        r#"{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":1,"resetsAt":1798401600,"status":"rejected"}}}"#,
        r#"{"status":"rejected","resetsAt":1798401600,"rateLimitType":"five_hour","isUsingOverage":true,"overageStatus":"allowed"}"#,
    ] {
        assert!(m.line(&event(info)).is_empty(), "{info}");
    }
    let refused = Limit {
        detail: "five_hour limit".into(),
        reset_ms: Some(1_798_401_600_000),
    };
    let info = r#"{"status":"rejected","resetsAt":1798401600,"rateLimitType":"five_hour","isUsingOverage":false}"#;
    assert_eq!(m.line(&event(info)), vec![Out::Limit(refused.clone())]);
    let words = r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1798401600"}"#;
    assert_eq!(finished(&m.line(words)).limit, Some(refused));
    assert_eq!(finished(&m.line(words)).limit, None, "taken by its result");
}

/// Two answers under one idle: what a turn that ran on into queued words ends with.
#[test]
fn queued_words_are_two_results_and_one_idle() {
    let out = run(include_str!("fixtures/queued-words.jsonl"));
    let ends: Vec<&Out> = out
        .iter()
        .filter(|o| matches!(o, Out::State { .. } | Out::Finished(_)))
        .collect();
    let [
        Out::State { idle: false },
        Out::Finished(first),
        Out::Finished(second),
        Out::State { idle: true },
    ] = ends[..]
    else {
        panic!("{ends:?}");
    };
    let both = first.clone().then(second.clone());
    assert_eq!(both.text, "SECOND");
    assert_eq!(both.output_tokens, 541);
    assert_eq!(both.cache_read, 2 * 21426);
    assert_eq!(both.cost_usd, second.cost_usd, "a running total, not a sum");
}
