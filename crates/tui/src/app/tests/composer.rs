//! The composer: typing, completion, history, sending.

use super::*;

use crate::app::composer::{PathCompletion, complete_path_word};

/// A bare line is not spent on the model while the operator's own run still waits: the line is
/// held and the sentence names the two doors. The request stays open while the card is up AND
/// after esc, which does not end the run, so the hold cannot be keyed on the card.
#[test]
fn a_bare_line_while_the_runs_request_is_open_is_not_spent_on_the_model() {
    let mut a = app();
    a.session_id = "s".into();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::PromptRequested {
            req_id: "r1".into(),
            job: "j1".into(),
            command: "sudo apt install mc".into(),
            question: Some("Continue? [Y/n]".into()),
            reading: letibot_sessionlog::PromptReading::Blocked,
        },
    )));
    // The card is put away, not answered - esc's own act. The daemon keeps the request
    // open and the run keeps waiting, which is exactly the window the measured `y` fell
    // through.
    a.key(Key::Esc);

    let spent = a.submit("y".into());
    assert!(
        spent.is_none(),
        "a bare `y` while the operator's own command waits must not become a prompt: {spent:?}"
    );
    assert_eq!(a.input(), "y", "the words are held, not swallowed");
    assert!(
        a.pending_prompts.is_empty(),
        "nothing was queued as a prompt either"
    );
}

/// And the refusal answers nothing, in the head rather than in the matcher: Enter in the card's box
/// is what turns words into an `Action`, so a refusal that still answered the marked row would hand
/// the daemon a grant nobody chose. No action, the words still in the box, the ask still open. A
/// line submitted from the composer is never the card's at all.
#[test]
fn words_the_marked_rung_cannot_use_answer_nothing_and_keep_themselves() {
    use letibot_sessionlog::event::{OnTimeout, OptionKind};
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.open.push(decision_with(&[
        OptionKind::AllowOnce,
        OptionKind::AllowSession,
        OptionKind::AllowAlways,
        OptionKind::RejectOnce,
    ]));
    a.open[0].on_timeout = OnTimeout::Deny;
    let pushed = a.open.len();
    // The card arrived: the frame that carried it is what settles who has the keys, and this
    // fixture pushes it a frame late (`App::sync_front`).
    a.sync_front();

    // A line typed under the card is the prompt it was typed as: the top rung takes no words, and
    // reads none.
    typed(&mut a, "a message for the model");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Prompt("a message for the model".into())),
        "the composer's line answers nothing at all"
    );
    assert_eq!(a.open.len(), pushed, "the ask is still open");

    // The top rung grants one call and takes no words, so a sentence sent from the card's box on it
    // is refused rather than spent or dropped. `tab` drops into the box with the mark left on it.
    assert!(a.card_focus, "the line went: the card has the keys");
    assert_eq!(a.sel, 0, "the top rung is marked");
    into_the_box(&mut a);
    typed(&mut a, "a message for the model");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "words the rung cannot use must answer nothing at all"
    );
    // The card is still open, the words are still in its box, and the notice says which rungs do
    // take them - rather than the courtesy line, which would mean the marked row had been answered.
    assert_eq!(a.open.len(), pushed, "the ask was answered anyway");
    assert_eq!(a.card_field.text(), "a message for the model");
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains("takes no words"), "{said}");
    assert!(said.contains("deny"), "{said}");
    assert!(said.contains("always-allow"), "{said}");
    assert!(!said.contains("answered the ask"), "{said}");

    // Up to the refusal - the last rung - and the same words are its reason: back into the box,
    // one Enter, and the ask is answered.
    assert_eq!(a.key(Key::Up), None);
    assert_eq!(a.sel, 3, "the refusal is marked");
    assert_eq!(a.key(Key::Down), None, "and the box again");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Answer {
            req_id: "d1".into(),
            option_id: "deny".into(),
            pattern: None,
            note: Some("a message for the model".into())
        })
    );
}

/// A `!` line's word completes as a file name, the way a shell's does - the
/// operator's `! ./stroppy/build/stroppy`, typed out whole because nothing offered it.
#[test]
fn a_bang_lines_word_completes_against_the_workspace() {
    let d = path_fixture();
    let ws = d.to_str().unwrap();
    let line = |t: &str| complete_path_word(t, ws);
    // A path in command position: one directory, then the next, then the file.
    assert_eq!(
        line("! ./st"),
        Some(PathCompletion::Line("! ./stroppy/".into()))
    );
    assert_eq!(
        line("! ./stroppy/build/st"),
        Some(PathCompletion::Line("! ./stroppy/build/stroppy ".into()))
    );
    // An argument completes as a file; two matches extend to what they share.
    match line("! cat REA") {
        Some(PathCompletion::Choices { line, names }) => {
            assert_eq!(line, "! cat README.");
            assert_eq!(names, vec!["README.md".to_string(), "README.old".into()]);
        }
        other => panic!("{other:?}"),
    }
    // A space in a name is escaped, as a shell would need it.
    assert_eq!(
        line("! cat my"),
        Some(PathCompletion::Line("! cat my\\ file.txt ".into()))
    );
    // Hidden names only when asked for.
    assert_eq!(
        line("! cat .hi"),
        Some(PathCompletion::Line("! cat .hidden ".into()))
    );
    assert!(
        matches!(line("! ls "), Some(PathCompletion::Choices { names, .. }) if !names.iter().any(|n| n.starts_with('.')))
    );
    // The command word, spelled as a word, is the history's to complete, not a file's.
    assert_eq!(line("! REA"), None);
    // Nothing matches, a quote or a `$` in the word: left to the line completions.
    assert_eq!(line("! cat zzz"), None);
    assert_eq!(line("! cat \"REA"), None);
    assert_eq!(line("! cat $HO"), None);
    let _ = std::fs::remove_dir_all(&d);
}

/// The same, through the keys: Tab completes the composer, and the choices are drawn
/// in the completion row while the line is unchanged.
#[test]
fn tab_on_a_bang_line_completes_the_path_and_shows_the_choices() {
    let d = path_fixture();
    let mut a = app();
    a.wiring.workspace = d.to_str().unwrap().into();
    typed(&mut a, "! cat ./stro");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! cat ./stroppy/");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! cat ./stroppy/build/");
    let mut b = app();
    b.wiring.workspace = d.to_str().unwrap().into();
    typed(&mut b, "! cat REA");
    b.key(Key::Tab);
    assert_eq!(b.input(), "! cat README.");
    let screen = b.screen(100, 20).join("\n");
    assert!(
        screen.contains("README.md") && screen.contains("README.old"),
        "{screen}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn alt_up_recalls_the_queued_line_for_editing_and_takes_it_back() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    typed(&mut a, "also fix the parser");
    a.key(Key::Enter);
    typed(&mut a, "and add a test for it");
    a.key(Key::Enter);
    assert_eq!(a.pending_prompts.len(), 1);
    // alt-↑ with an empty composer: the queue comes back, the take-back rides.
    let keys: Vec<Key> = rano::term::decode(b"\x1b[1;3A")
        .into_iter()
        .filter_map(key_of)
        .collect();
    assert_eq!(keys, vec![Key::AltUp], "the terminal's alt-↑ decodes to it");
    assert_eq!(a.key(Key::AltUp), Some(Action::WithdrawPrompts));
    assert_eq!(a.input(), "also fix the parser\nand add a test for it");
    assert!(a.pending_prompts.is_empty(), "recalled, not held");
    // The operator edits and sends; the edited line queues fresh, and the
    // daemon's take-back means it replaces the original rather than
    // stacking onto it.
    typed(&mut a, " — no, just the parser");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Prompt(
            "also fix the parser\nand add a test for it — no, just the parser".into()
        ))
    );
    assert_eq!(a.pending_prompts.len(), 1);
}

/// Tab mid-turn sends on the queue lane: its own entry, never merged with a steer, drawn as
/// waiting for the turn, and taken back by alt-↑ with the rest.
#[test]
fn tab_mid_turn_queues_the_prompt_for_after_the_turn() {
    use letibot_sessionlog::PromptDelivery;
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    echoes(&mut a, letibot_sessionlog::FEATURE_QUEUE_PROMPT);
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    typed(&mut a, "then write the changelog");
    let Some(Action::Prompt(p)) = a.key(Key::Tab) else {
        panic!("tab mid-turn sends");
    };
    assert_eq!(p.delivery, PromptDelivery::Queue);
    assert_eq!(p.text, "then write the changelog");
    typed(&mut a, "use the short form");
    let Some(Action::Prompt(p)) = a.key(Key::Enter) else {
        panic!("enter sends");
    };
    assert_eq!(p.delivery, PromptDelivery::Steer, "enter still steers");
    assert_eq!(
        a.pending_prompts.len(),
        2,
        "a steer does not join a queued prompt"
    );
    let s = a.screen(100, 30).join("\n");
    assert!(s.contains("queued for after this turn"), "{s}");

    assert_eq!(a.key(Key::AltUp), Some(Action::WithdrawPrompts));
    assert!(
        a.after_turn.is_empty(),
        "the take-back cancels the queued one too"
    );
}

/// The daemon's half of the negotiation, as it arrives right after the `Hello`.
fn echoes(a: &mut App, feature: &str) {
    a.apply(ServerFrame::Features {
        accepted: vec![feature.to_string()],
    });
}

/// A daemon that never echoed the queue lane gets a steer, not a `delivery: Queue` it would drop:
/// the two are different promises to the person who pressed Tab.
#[test]
fn a_queue_prompt_is_not_sent_to_a_daemon_that_did_not_echo_the_feature() {
    use letibot_sessionlog::PromptDelivery;
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    typed(&mut a, "then write the changelog");
    let Some(Action::Prompt(p)) = a.key(Key::Tab) else {
        panic!("tab mid-turn still sends something");
    };
    assert_eq!(
        p.delivery,
        PromptDelivery::Steer,
        "a daemon that did not echo the lane steers"
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("older build") && said.contains("steers"),
        "the head says why: {said}"
    );
    assert!(
        a.after_turn.is_empty(),
        "nothing was queued for a turn that will not come"
    );
}

/// Idle, Tab is completion as before: nothing is sent.
#[test]
fn tab_with_no_turn_running_sends_nothing() {
    let mut a = app();
    typed(&mut a, "hello");
    assert_eq!(a.key(Key::Tab), None);
    assert_eq!(a.input(), "hello");
}

/// Up browses history whatever is queued, as in a shell: the operator reaching for a past `/pane`
/// with a prompt queued got the queue taken back instead.
#[test]
fn up_with_a_queued_prompt_walks_history_and_leaves_the_queue() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    typed(&mut a, "also fix the parser");
    a.key(Key::Enter);
    typed(&mut a, "/pane");
    a.key(Key::Enter);
    a.key(Key::Esc);
    assert_eq!(a.pending_prompts.len(), 1);
    assert_eq!(a.key(Key::Up), None, "no take-back rides with a recall");
    assert_eq!(a.input(), "/pane");
    assert_eq!(a.pending_prompts, vec!["also fix the parser".to_string()]);
}

/// A line typed while the conversation is still being imported is refused and its words go back to
/// the field: the daemon would answer it against the whole history, and showing it as `queued` for
/// a turn nobody started would append the rest of the import after the conversation's answer.
#[test]
fn a_line_typed_during_an_import_is_held_in_the_composer() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Filling {
            what: "importing an opencode conversation".into(),
            unit: "parts".into(),
            done: 0,
            total: 100,
        },
    )));
    for c in "hold me".chars() {
        a.key(Key::Char(c));
    }
    assert_eq!(
        a.key(Key::Enter),
        None,
        "nothing leaves the head while an import is running"
    );
    assert_eq!(
        a.input(),
        "hold me",
        "the words are still the operator's, in the field they typed them into"
    );
    let s = a.screen(100, 30).join("\n");
    assert!(s.contains("still being imported"), "{s}");
}

/// The held `!` line is recallable, and the take-back rides with it: alt-↑ on an empty composer
/// pulls the line back AND asks the daemon to drop it, because a command that ran after it was
/// visibly taken back would be work nobody re-asked for.
#[test]
fn a_held_bang_line_is_recalled_by_alt_up_and_the_take_back_rides_with_it() {
    let mut a = app();
    typed(&mut a, "! make -j8");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::OperatorShell {
            line: "! make -j8".into()
        })
    );
    assert_eq!(a.key(Key::AltUp), Some(Action::WithdrawPrompts));
    assert_eq!(a.input(), "! make -j8", "the line is back for editing");
    assert!(a.pending_prompts.is_empty(), "the echo stood down");
    // And the edited resend is a `!` line again, not prose that happens to have
    // lost the bang it would need.
    a.key(Key::End);
    typed(&mut a, " && echo done");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::OperatorShell {
            line: "! make -j8 && echo done".into()
        })
    );
}

/// `!!` is a command, not a repeat: there is no history in this composer to repeat from, and the
/// other reading would make the same bytes mean two things depending on state nobody can see. So
/// `!!` carries the command `!`, and the shell answers for itself. `!x` is pinned beside it.
#[test]
fn a_double_bang_is_a_command_not_a_repeat() {
    let mut a = app();
    typed(&mut a, "!!");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::OperatorShell { line: "!!".into() })
    );
    assert_eq!(
        letibot_sessionlog::operator_shell_command("!!"),
        Some("!"),
        "the command the daemon will run is `!`, and nothing else"
    );
}

/// A verb the head will refuse is not offered: the joined list is built from the two OWNERS rather
/// than from what a person could type (`/bash`, `/write`), since neither half acts on those and a
/// completion that suggests one is a remedy that does not work.
#[test]
fn completion_offers_nothing_neither_half_will_act_on() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::DAEMON_VERBS_KEY.into(),
            value: "gate,job".into(),
            source: "default".into(),
            editable: String::new(),
            choices: Vec::new(),
            tools: Vec::new(),
        }],
    });
    let all: Vec<String> = a.command_names().into_iter().map(|(n, _)| n).collect();
    for invented in ["bash", "write", "sh", "exec"] {
        assert!(
            !all.iter().any(|n| n == invented),
            "`/{invented}` is offered and neither half acts on it"
        );
    }
}

#[test]
fn a_multi_line_prompt_grows_the_field_and_the_caret_follows() {
    let mut a = app();
    typed(&mut a, "first line");
    a.key(Key::SoftEnter);
    typed(&mut a, "second line");
    let screen = a.screen(80, 24);
    let (row, _) = a.cursor().unwrap();
    assert!(screen[row].contains("second line"), "{:?}", screen[row]);
    assert!(
        screen[row - 1].contains("first line"),
        "{:?}",
        screen[row - 1]
    );
    // Enter still sends the whole thing, both lines.
    match a.key(Key::Enter) {
        Some(Action::Prompt(t)) => assert_eq!(t, "first line\nsecond line"),
        other => panic!("{other:?}"),
    }
    // …and Up recalls it.
    a.key(Key::Up);
    assert_eq!(a.input(), "first line\nsecond line");
}

#[test]
fn a_pasted_stack_trace_collapses_and_is_sent_in_full() {
    let mut a = app();
    typed(&mut a, "why does this happen: ");
    let trace: String = (0..40).map(|i| format!("  at frame {i}\n")).collect();
    a.key(Key::Paste(trace));
    assert!(a.input().contains("[Pasted #1"), "{}", a.input());
    // The composer stayed small; the conversation did not scroll away.
    assert!(a.editor.height(a.composer_cols(), 24) <= 2);
    match a.key(Key::Enter) {
        Some(Action::Prompt(t)) => {
            assert!(t.contains("at frame 39"));
            assert!(!t.contains("[Pasted"));
        }
        other => panic!("{other:?}"),
    }
}

/// The panes and the promote, reachable as verbs. A pane openable only by a chord is unreachable
/// from a pipe and unteachable by `/help`, and a verb nobody lists is a verb nobody finds. The
/// chords stay - they are faster - and every pair ends in one function, so the two cannot drift.
#[test]
fn the_panes_and_the_promote_are_reachable_as_verbs() {
    // `/todos` opens the pane and asks the daemon for the list, exactly as `ctrl-t`.
    let mut a = app();
    assert_eq!(a.submit("/todos".into()), Some(Action::ListTodos));
    assert!(a.is_open(Surface::Todos));
    // …and closes it again, with no read the second time - a read on the way out
    // would be a round trip for a screen that is going away.
    assert_eq!(a.submit("/todos".into()), None);
    assert!(!a.is_open(Surface::Todos));
    // The chord and the verb agree.
    let mut b = app();
    assert_eq!(b.key(Key::CtrlT), Some(Action::ListTodos));
    assert!(b.is_open(Surface::Todos), "the chord opens the same pane");

    // The subagent tree is the same shape: no bootstrap read, because the tree is
    // folded from durable `Subagent` events a snapshot already carries.
    let mut c = app();
    assert_eq!(c.submit("/subagents".into()), None);
    assert!(c.is_open(Surface::Subagents));
    c.submit("/subagents".into());
    assert!(!c.is_open(Surface::Subagents));

    // `/peek ID` reads one subagent, and remembers it is waiting so Esc can cancel.
    let mut d = app();
    d.session_id = "s1".into();
    assert_eq!(
        d.submit("/peek s-abc".into()),
        Some(Action::Peek("s-abc".into()))
    );
    assert_eq!(d.sub_out_pending.as_deref(), Some("s-abc"));
    // A bare `/peek` says how it is used rather than sending an empty id to a
    // daemon that would answer with a refusal nobody asked for.
    let mut e = app();
    e.session_id = "s1".into();
    assert_eq!(e.submit("/peek".into()), None);
    assert!(e.sub_out_pending.is_none());

    // `/resume ID` brings an on-disk session back *and goes there*: the switch rides
    // the `Sessions` reply, which is what `want_new_session` means.
    let mut f = app();
    f.session_id = "s1".into();
    assert_eq!(
        f.submit("/resume s-xyz".into()),
        Some(Action::ResumeSession("s-xyz".into()))
    );
    assert!(f.want_new_session);

    // `/promote` needs a command actually running, and says which of the two
    // silences it is in - the distinction the chord was fixed for.
    let mut g = app();
    g.session_id = "s1".into();
    assert_eq!(g.submit("/promote".into()), None, "nothing is running");
    let mut h = app();
    h.session_id = "s1".into();
    h.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    h.apply(ServerFrame::Event(env(
        2,
        testing::proposed_on("t1", "c1", "bash", "\"cargo test\""),
    )));
    // A turn whose state has already gone terminal but whose CALL is still running:
    // the case the guard exists for, because the two come apart.
    h.apply(ServerFrame::Event(env(3, testing::turn_finished("t1"))));
    h.apply(ServerFrame::Event(env(
        4,
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "bash".into(),
            access: Default::default(),
            holds: None,
        },
    )));
    // The premise is the two questions apart: the turn's state name says the round is over while the
    // call it proposed still executes, so `turn_generating` is false and the head is plainly busy.
    // That gap is why `/promote` cannot be gated on the turn and must ask the calls.
    assert!(!h.turn_generating(), "the premise: the round is over");
    assert!(h.turn_busy(), "the premise: and the model is still working");
    assert!(h.running_call().is_some(), "and its command is not");
    assert_eq!(h.submit("/promote".into()), Some(Action::Promote));
    assert_eq!(
        h.key(Key::CtrlO),
        Some(Action::Promote),
        "the chord and the verb are one action"
    );
}

/// A verb this head has never heard of is the daemon's to refuse: a head-side allowlist is a second
/// copy of the daemon's table, and a verb added on the other side stays unreachable until this head
/// is rebuilt. The daemon answers an unknown verb by name, so the answer lives there.
#[test]
fn a_verb_the_head_has_never_heard_of_goes_to_the_daemon_unjudged() {
    let mut a = app();
    a.session_id = "s1".into();
    match a.submit("/import foo.json".into()) {
        Some(Action::Slash { line }) => assert_eq!(line, "import foo.json"),
        other => panic!("an unknown verb must reach the daemon, got {other:?}"),
    }
    // No verdict from this head: the notice is not set, because the answer is the
    // daemon's to give and it arrives on the session log.
    assert!(
        a.input().is_empty(),
        "the head kept the line instead of sending it: {:?}",
        a.input()
    );

    // A head verb is still the head's and is not forwarded - the arms above
    // the fallthrough keep it, which is what makes the fallthrough safe.
    let mut b = app();
    b.session_id = "s1".into();
    assert_eq!(b.submit("/status".into()), None, "/status opens a pane");
    assert!(b.is_open(Surface::Stats), "and it really opened it");
    assert_eq!(b.submit("/quit".into()), Some(Action::Quit));
    // …and `models` with no argument is the menu, not a daemon round trip.
    let mut c = app();
    c.session_id = "s1".into();
    assert!(matches!(c.submit("/models".into()), Some(Action::Settings)));
    assert!(c.pick == Some(Pick::Model), "the menu opened");
}

/// Up recalls the session's prompts, not only this head's: a fresh head attached to a session with
/// earlier prompts recalls them, newest first, after the ones it typed itself. Another speaker's
/// rows (a harness notice) are not prompts.
#[test]
fn up_recalls_the_sessions_earlier_prompts_after_a_restart() {
    let mut a = app();
    let user = |text: &str, speaker: letibot_transcript::Speaker| TranscriptItem::User {
        parts: vec![UserPart::Text { text: text.into() }],
        speaker,
    };
    let rows = [
        (
            "u.0",
            user(
                "first prompt of yesterday",
                letibot_transcript::Speaker::Operator,
            ),
        ),
        (
            "u.1",
            user("a harness notice", letibot_transcript::Speaker::Agent),
        ),
        (
            "u.2",
            user(
                "! ./build/stroppy help",
                letibot_transcript::Speaker::Operator,
            ),
        ),
        (
            "u.3",
            user(
                "last prompt before restart",
                letibot_transcript::Speaker::Operator,
            ),
        ),
    ];
    for (i, (id, item)) in rows.into_iter().enumerate() {
        let n = i as u64 * 2;
        a.apply(ServerFrame::Event(env(
            n + 1,
            testing::appended(id, "user"),
        )));
        a.apply(ServerFrame::Event(env(
            n + 2,
            SessionEvent::TranscriptContent {
                item_id: id.into(),
                item: Box::new(item),
            },
        )));
    }
    // Nothing typed in this head yet: Up walks the session's own prompts.
    a.key(Key::Up);
    assert_eq!(a.input(), "last prompt before restart");
    a.key(Key::Up);
    assert_eq!(a.input(), "! ./build/stroppy help");
    a.key(Key::Up);
    assert_eq!(
        a.input(),
        "first prompt of yesterday",
        "the notice is not a prompt"
    );
}

#[test]
fn the_body_a_frame_builds_does_not_grow_with_the_session() {
    // At the renderer rather than at the lexer. The old shape cloned the
    // whole history into every frame; this asserts the frame is the window.
    let mut a = app();
    for i in 0..400u64 {
        a.apply(ServerFrame::Event(env(
            i * 2 + 1,
            testing::appended(&format!("s.{i}"), "user"),
        )));
        a.apply(ServerFrame::Event(env(
            i * 2 + 2,
            testing::content(&format!("s.{i}"), "a line of conversation"),
        )));
    }
    let screen = a.screen(80, 24);
    assert_eq!(screen.len(), 24);
    assert!(a.body_len > 400, "the history is there: {}", a.body_len);
}

/// The live `!` row draws only the candidates that fit, and the cut is made while collecting rather
/// than by `trim_to` at the end: the collection is where the cost was, since cloning and joining
/// two thousand matches per frame to throw them away is the whole expense. Newest first, no marker.
#[test]
fn the_bang_row_draws_only_the_candidates_that_fit() {
    let mut a = app();
    for i in 0..200u64 {
        shell_row(
            &mut a,
            i * 2 + 1,
            &format!("s.{i}"),
            "assistant",
            bash_row(&format!("cargo test {i}")),
        );
    }
    typed(&mut a, "! cargo");
    let row = a.shell_completions_line(40).expect("the row");
    assert!(visible_width(&row) <= 40, "the row fits: {row}");
    assert!(row.contains("! cargo test 199"), "the newest leads: {row}");
    assert!(
        !row.contains("! cargo test 0"),
        "and the far end is never collected: {row}"
    );
}

#[test]
fn rendering_the_history_does_not_grow_with_the_session_either() {
    let mut a = app();
    let n = 400u64;
    for i in 0..n {
        a.apply(ServerFrame::Event(env(
            i * 2 + 1,
            testing::appended(&format!("s.{i}"), "user"),
        )));
        a.apply(ServerFrame::Event(env(
            i * 2 + 2,
            testing::content(&format!("s.{i}"), "a line of conversation"),
        )));
        // A frame per event, which is what the driver does: the walk has to
        // have caught up before the next row lands or nothing is re-rendered.
        let _ = a.screen(80, 24);
    }
    assert!(
        a.hist_renders < 4 * n,
        "{n} rows cost {} row renders; a full rebuild per row would be about {}",
        a.hist_renders,
        n * n / 2
    );
}

/// `!send LINE` is a verb, and it is checked before the bare `!`: `!send Y` is also a good `!` line
/// (`send Y` is a program nobody has), so the verb has to be taken first, through the same kind of
/// shared parse `!term` uses. A bare `!send` is an Enter, and `!sender` is an ordinary line.
#[test]
fn the_send_verb_is_recognised_before_the_bare_bang() {
    let mut a = app();
    assert_eq!(
        a.submit("!send Y".into()),
        Some(Action::SendLine { line: "Y".into() })
    );
    assert_eq!(
        a.submit("!send".into()),
        Some(Action::SendLine {
            line: String::new()
        }),
        "a bare `!send` is an Enter, which is a real answer"
    );
    assert_eq!(
        a.submit("!send yes please".into()),
        Some(Action::SendLine {
            line: "yes please".into()
        }),
        "the text is one line and is not re-split"
    );
    // No echo. A `!` line leaves an echo because a `User` row is coming to retire it;
    // a `!send` line goes into a running program's stdin and leaves no row behind, so an
    // echo would be this head claiming a line the transcript will never carry.
    assert!(
        a.pending_prompts.is_empty(),
        "a `!send` must not join the pending prompts: {:?}",
        a.pending_prompts
    );
    // The near misses fall through to the operator's own shell line, which is what they
    // always were.
    for line in ["!sender x", "!sends x", "!send-mail"] {
        assert!(
            matches!(a.submit(line.into()), Some(Action::OperatorShell { .. })),
            "`{line}` is an ordinary `!` line"
        );
    }
}

/// A question can be answered: it carries `options: []` with the model's choices in `choices`, so a
/// ladder bounded on `options.len()` is a ladder with nothing to wrap on. The three answers are
/// the index, the choice's own text, and free text - the last a first-class one - and the words
/// come from the card's own reply box, never from the composer's line.
#[test]
fn a_question_is_drawn_with_its_choices_and_can_be_answered_three_ways() {
    use letibot_sessionlog::event::OnTimeout;
    let question = |choices: &[&str]| {
        let mut d = decision_with(&[]);
        d.kind = "question".into();
        d.summary = "which database should the migration target?".into();
        d.choices = choices.iter().map(|c| (*c).to_string()).collect();
        d.on_timeout = OnTimeout::Deny;
        d
    };
    let one = question(&["postgres", "sqlite", "a new one"]);
    // The card came up over an empty composer and has the keys; `↓` off the last row is the box.
    let to_the_box = |a: &mut App| {
        a.sync_front();
        for _ in 0..3 {
            a.key(Key::Down);
        }
        assert!(a.card_in_field, "through the rows into the box");
    };

    // The card draws the model's choices and its own reply box, and does not claim
    // the ask offered none - which is what it said while drawing an empty ladder.
    let a = app();
    let card = a.decision_lines(&one, 200).join("\n");
    assert!(
        card.contains("which database should the migration target?"),
        "{card}"
    );
    for c in ["postgres", "sqlite", "a new one"] {
        assert!(
            card.contains(c),
            "the choice {c:?} is not on the card: {card}"
        );
    }
    // A question's rows are prose, so there is no `(option_id)` beside them - and the
    // box offers the reply rather than naming an id the question has not got.
    assert!(card.contains("reply to this card…"), "{card}");
    assert!(!card.contains("type the id"), "{card}");

    // 1. By index, with the arrows and Enter. The marker is the answer, the same
    // contract every other ladder in this file keeps.
    let mut a = app();
    a.open.push(one.clone());
    assert_eq!(a.sel, 0);
    assert_eq!(a.key(Key::Down), None, "moving is not answering");
    assert_eq!(a.sel, 1);
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { req_id, answer }) => {
            assert_eq!(req_id, "d1");
            assert_eq!(answer.option, Some(1));
            assert_eq!(answer.free, None, "an index answer says no words");
        }
        other => panic!("the marked row is the answer, got {other:?}"),
    }

    // 2. By the choice's own text, which is how a person answers a menu they
    // were shown. Answered as an INDEX rather than as free prose, because the model
    // should get back which of the three it offered.
    let mut a = app();
    a.open.push(one.clone());
    to_the_box(&mut a);
    typed(&mut a, "sqlite");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(answer.option, Some(1), "{answer:?}");
            assert_eq!(answer.free, None, "{answer:?}");
        }
        other => panic!("a choice's own text is that choice, got {other:?}"),
    }
    // Case and surrounding whitespace are a person's, not a spelling test - but the WORDS still have
    // to be the choice's: `PostgreSQL` is not `postgres`, so it is free text, while `  SQLITE  ` is
    // the second choice wearing a person's casing and spacing.
    let mut a = app();
    a.open.push(one.clone());
    to_the_box(&mut a);
    typed(&mut a, "  SQLITE  ");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(answer.option, Some(1), "{answer:?}")
        }
        other => panic!("got {other:?}"),
    }
    let mut a = app();
    a.open.push(one.clone());
    to_the_box(&mut a);
    typed(&mut a, "PostgreSQL");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(
                answer.option, None,
                "not a choice, so it is words: {answer:?}"
            );
            assert_eq!(answer.free.as_deref(), Some("PostgreSQL"));
        }
        other => panic!("got {other:?}"),
    }

    // 3. Free text - a sentence the model did not offer. This is the field the
    // requirement names as first-class; a line typed in the composer under the same
    // card is a prompt and reaches none of these arms.
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.open.push(one.clone());
    to_the_box(&mut a);
    typed(&mut a, "neither — split it into two migrations");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(answer.option, None);
            assert_eq!(
                answer.free.as_deref(),
                Some("neither — split it into two migrations")
            );
        }
        other => panic!("a typed sentence is an answer, got {other:?}"),
    }
    let mut b = app();
    b.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    b.open.push(one);
    b.sync_front();
    typed(&mut b, "neither — split it into two migrations");
    assert!(matches!(b.key(Key::Enter), Some(Action::Prompt(_))));
    assert_eq!(b.open.len(), 1, "the composer's line answered nothing");

    // And a question whose model offered nothing is still answerable in words.
    // This is the boundary the call sites have to agree about: no rows, so no
    // marked answer and no digits - the box is the card's only part.
    let bare = question(&[]);
    let mut a = app();
    a.open.push(bare.clone());
    a.sync_front();
    assert!(
        !a.card_focus,
        "no rows to mark: nothing is focused by arrival"
    );
    assert_eq!(a.key(Key::Enter), None, "there is no marked row to take");
    assert_eq!(a.key(Key::Char('2')), None, "and no row 2");
    assert_eq!(a.input(), "2", "the digit was the prompt's");
    a.key(Key::CtrlC);
    assert_eq!(a.key(Key::Up), None, "↑ goes into the box");
    typed(&mut a, "do whatever you think is best");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(answer.option, None, "{answer:?}");
            assert_eq!(
                answer.free.as_deref(),
                Some("do whatever you think is best")
            );
        }
        other => panic!("got {other:?}"),
    }
    // An empty box on a question with no choices answers nothing rather than
    // sending an empty answer the daemon would refuse - a refusal the head can
    // predict is a keystroke thrown away.
    let mut a = app();
    a.open.push(bare);
    a.sync_front();
    a.key(Key::Up);
    assert_eq!(a.key(Key::Enter), None);
}

/// The operator's two other ways of answering: each choice can carry a note, and one can abstain or
/// type a reply. Both are read in the card's reply box, deliberately - the box is a real field on a
/// card driven by keys, so a script over a pipe reaches it as a person does (`↓` off the last row).
#[test]
fn a_question_takes_a_note_on_a_choice_and_an_abstention() {
    use letibot_sessionlog::event::OnTimeout;
    let question = |choices: &[&str]| {
        let mut d = decision_with(&[]);
        d.kind = "question".into();
        d.summary = "which database should the migration target?".into();
        d.choices = choices.iter().map(|c| (*c).to_string()).collect();
        d.on_timeout = OnTimeout::Deny;
        d
    };
    let one = question(&["postgres", "sqlite", "a new one"]);
    let at_the_box = |choices: &[&str]| {
        let mut a = app();
        a.open.push(question(choices));
        a.sync_front();
        // Rows to walk down, or nothing above the box to walk from: `↑` goes straight in.
        if choices.is_empty() {
            a.key(Key::Up);
        } else {
            for _ in 0..choices.len() {
                a.key(Key::Down);
            }
        }
        assert!(a.card_in_field, "through the rows into the box");
        a
    };

    // The card does not spell the two forms out on a row of its own: /help does.
    let a = app();
    let card = a.decision_lines(&one, 200).join("\n");
    assert!(!card.contains("type `abstain`"), "{card}");

    // A choice with the person's own note on it. The note rides the INDEX, so the
    // model gets back which of the three it offered *and* what was said about it  -
    // folding the note into free text would lose the choice it qualifies.
    let mut a = at_the_box(&["postgres", "sqlite", "a new one"]);
    typed(&mut a, "sqlite -- only for the CUDA box");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(answer.option, Some(1), "{answer:?}");
            assert_eq!(answer.note.as_deref(), Some("only for the CUDA box"));
            assert_eq!(answer.free, None, "the note is not free text: {answer:?}");
            assert!(!answer.abstain);
        }
        other => panic!("a note on a choice is that choice and its note, got {other:?}"),
    }
    // Case and spacing are a person's, and the separator does not have to be spaced.
    let mut a = at_the_box(&["postgres", "sqlite", "a new one"]);
    typed(&mut a, "  POSTGRES --the one we already run  ");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(answer.option, Some(0), "{answer:?}");
            assert_eq!(answer.note.as_deref(), Some("the one we already run"));
        }
        other => panic!("got {other:?}"),
    }

    // A note needs a choice to qualify. A separator with nothing before it, or a
    // choice with nothing after it, is not a note: both are the person's own words,
    // which is the answer they gave rather than the one a guess would make for them.
    for words in ["-- only for the CUDA box", "sqlite --", "sqlite --   "] {
        let mut a = at_the_box(&["postgres", "sqlite", "a new one"]);
        typed(&mut a, words);
        match a.key(Key::Enter) {
            Some(Action::AnswerQuestion { answer, .. }) => {
                assert_eq!(answer.option, None, "{words:?} became a choice: {answer:?}");
                assert_eq!(answer.note, None, "{words:?} became a note: {answer:?}");
                assert_eq!(answer.free.as_deref(), Some(words.trim()), "{answer:?}");
            }
            other => panic!("got {other:?}"),
        }
    }
    // A line that merely begins with a choice is not that choice. `sqlite is fine`
    // is a sentence; reading it as a note on `sqlite` would be the harness deciding
    // what a person meant.
    let mut a = at_the_box(&["postgres", "sqlite", "a new one"]);
    typed(&mut a, "sqlite is fine");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert_eq!(answer.option, None, "{answer:?}");
            assert_eq!(answer.free.as_deref(), Some("sqlite is fine"));
        }
        other => panic!("got {other:?}"),
    }

    // An abstention is a deliberate no-answer, and it is an answer. It goes through
    // the same frame as any other, saying so - not as an empty answer (which the daemon
    // refuses) and not as silence (which is no frame at all).
    let mut a = at_the_box(&["postgres", "sqlite", "a new one"]);
    typed(&mut a, "abstain");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => {
            assert!(answer.abstain, "{answer:?}");
            assert_eq!(answer.option, None, "{answer:?}");
            assert_eq!(answer.free, None, "an abstention is not words: {answer:?}");
            assert_eq!(answer.note, None);
        }
        other => panic!("an abstention is an answer, got {other:?}"),
    }
    // A person's casing and spacing are theirs, and the word is the whole line.
    let mut a = at_the_box(&["postgres", "sqlite", "a new one"]);
    typed(&mut a, "  Abstain  ");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => assert!(answer.abstain, "{answer:?}"),
        other => panic!("got {other:?}"),
    }
    // And a question that offered nothing can still be abstained from, which is the
    // case an abstention exists for: *I am not choosing between these.*
    let mut a = at_the_box(&[]);
    typed(&mut a, "abstain");
    match a.key(Key::Enter) {
        Some(Action::AnswerQuestion { answer, .. }) => assert!(answer.abstain, "{answer:?}"),
        other => panic!("got {other:?}"),
    }
    // The words are an answer, so they do not stay in the box - and the composer never held them.
    assert!(a.card_field.text().is_empty(), "{:?}", a.card_field.text());
    assert!(a.input().is_empty(), "{:?}", a.input());
}

/// A child whose completion arrived does not count: `answer` is `Some` on that event and no other,
/// so the row and the count agree without reading a clock. The session list is the one frame the
/// completion outlives, so a NEGATIVE measurement may not end a child that has not completed.
#[test]
fn a_child_whose_completion_arrived_does_not_count() {
    let mut a = app();
    // The child has ended, and the daemon's list agrees: no turn is generating in it.
    let mut list = a_family();
    list[1].status.running = false;
    a.apply(hello("s", list, Hub::new("s").snapshot()));
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));
    assert!(
        count_row(&mut a).contains("1 subagent running"),
        "the premise: the child is up and counted"
    );
    // The completion, carrying the child's answer's first line.
    a.apply(ServerFrame::Event(env(
        2,
        child_event("s-sub-1", "done", Some("3529 files")),
    )));
    assert_eq!(a.subagents[0].state, "done");
    assert_eq!(a.subagents[0].answer.as_deref(), Some("3529 files"));
    assert!(a.subagents[0].is_finished());
    let screen = a.screen(100, 24).join("\n");
    assert!(
        !screen.contains("subagent running"),
        "a finished child is still counted:\n{screen}"
    );
    // And it is drawn where finished children go, under the fold - with `s-sub-2`, the
    // child this head never watched, which the list rebuilt and which is finished too.
    a.key(Key::CtrlG);
    let pane = a.screen(100, 24).join("\n");
    assert!(pane.contains("finished (2)"), "{pane}");
    assert!(
        !pane.contains("[~]"),
        "a finished child wears a live mark:\n{pane}"
    );
}

/// A settlement line is one line, however long the fact inside it is: the `task` given a subagent is
/// a brief of thousands of characters and [`folded_notice`] folds it in, because what a child was
/// asked is the one fact the notice cannot say for itself. The trim is [`session_text_cols`]' width.
#[test]
fn a_completion_row_holds_a_whole_brief_on_one_line() {
    const BRIEF: &str = "You are implementing one feature in the letibot repository, in your own git worktree. Read this whole brief before touching anything. The repo is at ~/Projects/letibot, the workspace root you are in, and main must not be touched.";
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    // The row after the `Hello`, because attaching rewrites the pane: a child this head
    // watched spawn is what `SubagentState` is for, and the fixture has to be in the state the
    // live head is in when the notice arrives.
    a.subagents = vec![SubagentState {
        session_id: "s-sub-1".into(),
        state: "failed".into(),
        generating: false,
        prompt: String::new(),
        role: "coder".into(),
        task: BRIEF.into(),
        model: String::new(),
        answer: None,
        spawned_ms: 0,
        slug: String::new(),
    }];
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TranscriptAppended {
            item_id: "s.0".into(),
            kind: "user".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        },
    )));
    a.apply(ServerFrame::Event(env(
            2,
            SessionEvent::TranscriptContent {
                item_id: "s.0".into(),
                item: Box::new(TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Agent,
                    parts: vec![letibot_transcript::UserPart::Text {
                        text: "[task] a subagent you started has finished:\n  - `s-sub-1` failed: the cap is spent\nFull answer: `task_result` task=\"s-sub-1\".".into(),
                    }],
                }),
            },
        )));
    let screen = a.screen(100, 30);
    let rows: Vec<&String> = screen.iter().filter(|l| l.contains("s-sub-1")).collect();
    assert_eq!(
        rows.len(),
        1,
        "the settlement drew {} rows instead of one:\n{:#?}",
        rows.len(),
        rows
    );
    let row = rows[0];
    assert!(row.contains("You are implementing one feature"), "{row:?}");
    assert!(row.contains("session · "), "{row:?}");
    assert!(row.contains('…'), "the line was not elided: {row:?}");
    assert!(
        !screen
            .iter()
            .any(|l| l.contains("main must not be touched")),
        "the tail of the brief reached the glass:\n{}",
        screen.join("\n")
    );
}

/// A draft in the composer survives an ask on BOTH keys: Enter on a permission whose row the line
/// does not name holds the words, and `up` must not recall a queued line over a draft either -
/// readline's own history is what a half-typed line gets.
#[test]
fn an_open_ask_does_not_take_the_draft_on_enter_or_on_up() {
    use letibot_sessionlog::event::OptionKind;
    // Up, with a draft: the composer's own history walk, and the draft stays.
    let mut a = app();
    a.open.push(decision_with(&[
        OptionKind::AllowOnce,
        OptionKind::RejectOnce,
    ]));
    typed(&mut a, "half a thought");
    a.key(Key::Up);
    assert_eq!(
        a.input(),
        "half a thought",
        "the card's ladder moved and took the draft with it"
    );
    // The queued line is recalled only onto an EMPTY composer, so it cannot eat a draft.
    let mut b = app();
    b.open.push(decision_with(&[
        OptionKind::AllowOnce,
        OptionKind::RejectOnce,
    ]));
    b.pending_prompts.push("a queued line".into());
    typed(&mut b, "half a thought");
    assert!(
        b.key(Key::Up).is_none(),
        "a draft's Up is not the queue's recall"
    );
    assert_eq!(b.input(), "half a thought", "and the draft is untouched");
    assert_eq!(
        b.pending_prompts,
        vec!["a queued line".to_string()],
        "the queue was not taken back by a key that did not recall it"
    );

    // And with NO card up, which is where the recall is actually reachable: a card with options owns
    // `up` for its ladder, so the empty-composer guard is only ever exercised on the bare composer.
    // This is the assertion the two above cannot make.
    let mut c = app();
    c.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    c.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    typed(&mut c, "a sent line");
    c.key(Key::Enter);
    c.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptAppended {
            item_id: "s.0".into(),
            kind: "user".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        },
    )));
    // The entry the send left behind is stood down by hand, so the premise below is about ONE
    // queued line rather than about the sent one the coalescing already folded it into.
    c.pending_prompts.clear();
    c.pending_prompts.push("a queued line".into());
    // With nothing typed, alt-↑ IS the recall - the premise, so the refusal below is about the
    // draft and not about the key being dead.
    c.key(Key::AltUp);
    assert_eq!(c.input(), "a queued line", "the premise: the recall works");
    assert!(
        c.pending_prompts.is_empty(),
        "the premise: and it takes it back"
    );
    // Now with a draft: readline's own history, and the queue is not touched. The draft survives by
    // the editor's contract - a history walk keeps what it interrupted and `down` brings it back -
    // so this head's half is that `up` over a draft is not the queue's recall.
    c.set_composer("");
    c.pending_prompts.push("a queued line".into());
    typed(&mut c, "half a thought");
    assert!(
        c.key(Key::AltUp).is_none(),
        "alt-↑ over a draft is not the recall"
    );
    assert_eq!(c.input(), "half a thought");
    assert!(
        c.key(Key::Up).is_none(),
        "a draft's Up is not the queue's recall"
    );
    assert_eq!(
        c.input(),
        "a sent line",
        "the draft's Up is readline's: the previous entry"
    );
    assert_eq!(
        c.pending_prompts,
        vec!["a queued line".to_string()],
        "and the queue is not taken back on the way"
    );
    assert!(
        c.key(Key::Down).is_none(),
        "Down walks back out of the history"
    );
    assert_eq!(c.input(), "half a thought", "the draft survived the walk");
}

#[test]
fn tab_completes_a_slash_command_and_more_tabs_cycle_the_matches() {
    let mut a = app();
    a.editor.insert("/se");
    assert_eq!(a.key(Key::Tab), None);
    assert_eq!(a.input(), "/sessions");
    // "/s" matches three commands; the second Tab walks the cycle in table
    // order, and the cycle wraps.
    a.set_composer("/s");
    a.completion = None;
    a.key(Key::Tab);
    assert_eq!(a.input(), "/sessions");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/switch");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/status");
    // A verb this head implements is a verb `/s` reaches: `/subagents`, `/search`, `/standing`,
    // `/skills` and `/signals` joined the cycle with their panes, and naming them here is what
    // keeps this expectation from pinning a list that moved.
    a.key(Key::Tab);
    assert_eq!(a.input(), "/skills");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/signals");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/search");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/standing");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/subagents");
    // The two aliases: `/settings` and `/stats` are the dispatcher's aliases for `/config` and `/status`,
    // and both worked while neither was offered until the table gained them - the mechanism this
    // test is, catching a listed verb nobody could find.
    a.key(Key::Tab);
    assert_eq!(a.input(), "/settings");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/stats");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/sessions", "the cycle wraps");
    // A character typed on after a completion kills the cycle: the next
    // Tab matches fresh, and must not clobber what was typed.
    a.set_composer("/switch");
    a.completion = Some(("/sw".into(), vec!["switch".to_string()], 0));
    a.editor.insert("i");
    assert_eq!(a.input(), "/switchi");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/switchi", "no match, so nothing changed");
    // A prefix nothing matches is refused where it stands.
    a.set_composer("/zz");
    a.completion = None;
    a.key(Key::Tab);
    assert_eq!(a.input(), "/zz");
    assert!(a.notice.is_some(), "the refusal is said, not silent");
    // The live row above the composer lists the matches while typing.
    a.set_composer("/s");
    a.completion = None;
    let screen = a.screen(110, 24);
    assert!(
        screen
            .iter()
            .any(|l| l.contains("/sessions") && l.contains("/switch")),
        "the live completions row shows the matches:\n{}",
        screen.join("\n")
    );
}

/// A `!` line completes from what this session has actually run: the operator's own `!` rows and
/// the model's `bash` calls both become candidates, which is the feature in one sentence - suggest
/// me commands based on the conversation.
#[test]
fn a_bang_line_completes_from_the_sessions_own_rows() {
    let mut a = app();
    shell_row(
        &mut a,
        1,
        "u1",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![UserPart::Text {
                text: "! ls -la".into(),
            }],
        },
    );
    shell_row(
        &mut a,
        3,
        "a1",
        "assistant",
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: r#"{"command": "git status"}"#.into(),
            }],
            truncated: false,
        },
    );
    // The operator's own row is a candidate.
    typed(&mut a, "! ls");
    a.key(Key::Tab);
    assert_eq!(
        a.input(),
        "! ls -la",
        "the operator's own row is a candidate"
    );
    // The model's bash call is a candidate, as `! ` plus the command.
    a.set_composer("! git");
    a.completion = None;
    a.key(Key::Tab);
    assert_eq!(
        a.input(),
        "! git status",
        "the model's bash call is a candidate"
    );
}

/// The newest candidate wins the first Tab, and a second Tab cycles: the last thing the session ran
/// is the most likely thing to run again. The cycle does not wrap - when it is exhausted the model
/// is asked about the line in the composer, see [`App::shell_model_fallback`].
#[test]
fn the_newest_bang_candidate_wins_and_tab_cycles() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    shell_row(&mut a, 3, "u2", "user", operator_row("! ls ."));
    // `! ls` matches both; the newest (`! ls .`) wins the first Tab.
    typed(&mut a, "! ls");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! ls .", "the newest candidate wins");
    // A second Tab cycles to the older one.
    a.key(Key::Tab);
    assert_eq!(a.input(), "! ls -la", "the second Tab cycles");
    // The third Tab exhausts the history, and the hand-off is the model's: the composer stays on the
    // last candidate the history offered, so nothing just cycled past is shown again, and the ask is
    // for THAT line.
    a.key(Key::Tab);
    assert_eq!(
        a.input(),
        "! ls -la",
        "the composer stays on the last candidate"
    );
    let (prefix, id) = the_one_ask(&mut a);
    assert_eq!(prefix, "! ls -la", "asked about the line in the composer");
    // And the answer is cycled rather than the history's wrapping back.
    model_answers(&mut a, &id, "! ls -la", &["! ls -la --color"]);
    a.key(Key::Tab);
    assert_eq!(
        a.input(),
        "! ls -la --color",
        "the model's line is the cycle"
    );
}

/// The history is the first answer, and the model is not asked when it matches: a command this
/// session actually ran is a fact and a model's proposal is a guess, so the fact answers first and
/// the guess is never paid for. Asking anyway would spend a model call on every Tab.
#[test]
fn the_history_is_the_first_answer_and_the_model_is_not_asked_when_it_matches() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    typed(&mut a, "! ls");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! ls -la", "the session's own row answers");
    assert!(a.take_actions().is_empty(), "and no model was asked");
}

/// A prefix the history does not have asks the model once, and only once. The composer is untouched
/// while the ask is out - nothing is filled from a guess that has not arrived - and a second Tab in
/// that state is not a second call: the ask is filed under an id the head recognises.
#[test]
fn the_model_is_asked_once_for_a_prefix_the_history_does_not_have() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    typed(&mut a, "! git");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! git", "the composer is untouched while asking");
    let (prefix, id) = the_one_ask(&mut a);
    assert_eq!(prefix, "! git");
    assert!(a.notice.is_some(), "the wait is said, not silent");
    assert!(
        a.shell_ask.contains_key(&id),
        "filed under the id the head minted, which is the one it recognises"
    );
    a.key(Key::Tab);
    assert!(a.take_actions().is_empty(), "the same prefix is one call");
    assert_eq!(a.input(), "! git");
}

/// The answer is cached by (prefix, position), cycled, and never asked twice: `shell_ask` is the
/// asks in flight and `shell_suggestions` the answers, and the rule both exist for is that the same
/// prefix at the same transcript position is one model call.
#[test]
fn the_models_answer_is_cached_and_cycled_and_the_same_prefix_is_one_call() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    typed(&mut a, "! git");
    a.key(Key::Tab);
    let (_, id) = the_one_ask(&mut a);
    model_answers(&mut a, &id, "! git", &["! git status", "! git log"]);
    // The ask is retired and the answer is cached under the prefix it was for.
    assert!(a.shell_ask.is_empty(), "the ask was answered");
    assert_eq!(a.shell_suggestions.len(), 1, "and the answer is held");
    // The first Tab after the answer fills the composer with the model's first
    // line, and asks nothing.
    a.key(Key::Tab);
    assert_eq!(a.input(), "! git status", "the model's first line");
    assert!(a.take_actions().is_empty(), "answered from the cache");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! git log", "the second Tab cycles");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! git status", "and the model's own cycle wraps");
    assert!(a.take_actions().is_empty(), "still no call");
    // Back at the typed prefix: the cache is keyed by it, so this is the same ask
    // and not a third call.
    a.set_composer("! git");
    a.shell_model = None;
    a.key(Key::Tab);
    assert_eq!(
        a.input(),
        "! git status",
        "the same prefix, the same answer"
    );
    assert!(
        a.take_actions().is_empty(),
        "the same prefix at the same position is one call"
    );
}

/// A row landing makes the model's suggestion stale: a suggestion is built on the conversation as
/// it was when it was asked, so a conversation that moved is a different question. The cache and
/// the cycle both go with the rows, and the same prefix is a fresh ask.
#[test]
fn a_row_landing_makes_the_models_suggestion_stale() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    typed(&mut a, "! git");
    a.key(Key::Tab);
    let (_, id) = the_one_ask(&mut a);
    model_answers(&mut a, &id, "! git", &["! git status"]);
    assert_eq!(a.shell_suggestions.len(), 1, "the answer is cached");
    // A row lands.
    shell_row(
        &mut a,
        3,
        "a1",
        "assistant",
        TranscriptItem::Assistant {
            text: "done".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    assert!(
        a.shell_suggestions.is_empty(),
        "the cache went with the conversation it was built on"
    );
    assert!(a.shell_model.is_none(), "and so did the cycle");
    // The same prefix is a fresh ask at the new position, and the stale line never
    // reaches the composer.
    a.set_composer("! git");
    a.key(Key::Tab);
    assert_eq!(
        a.input(),
        "! git",
        "the stale suggestion does not fill the composer"
    );
    let (prefix, _) = the_one_ask(&mut a);
    assert_eq!(prefix, "! git", "asked again, at the new position");
}

/// An empty answer is an answer, and it is said once: the model was told a wrong suggestion is
/// worse than none, so nothing is a real answer - and a cache reading an empty list as not asked
/// would send a fresh call on every Tab for the same prefix.
#[test]
fn an_empty_answer_is_said_once_and_is_not_asked_for_again() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    typed(&mut a, "! git");
    a.key(Key::Tab);
    let (_, id) = the_one_ask(&mut a);
    model_answers(&mut a, &id, "! git", &[]);
    for _ in 0..3 {
        a.key(Key::Tab);
        assert_eq!(a.input(), "! git", "nothing is filled from nothing");
        assert!(a.take_actions().is_empty(), "an empty answer is an answer");
    }
    assert!(
        a.notice.as_deref().is_some_and(|n| n.contains("no ! line")),
        "and it is said plainly: {:?}",
        a.notice
    );
}

/// The model's lines are drawn as proposals and the history's as facts: a line that looks like the
/// operator typed it and did not is the same class of lie as an unattributed quote. The mark is
/// display-only, and a Tab fills the composer with the line itself.
#[test]
fn the_model_lines_are_drawn_as_proposals_and_the_historys_as_facts() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    typed(&mut a, "! ls");
    // The history answers first, with the line it actually ran.
    a.key(Key::Tab);
    assert_eq!(a.input(), "! ls -la", "the session's own line");
    // The next Tab exhausts the history and asks the model about that line.
    a.key(Key::Tab);
    let (prefix, id) = the_one_ask(&mut a);
    assert_eq!(prefix, "! ls -la");
    model_answers(
        &mut a,
        &id,
        "! ls -la",
        &["! ls -la --color", "! ls -la -R"],
    );
    // The live row carries both kinds, told apart: the session's own plain, the
    // model's marked. This is the requirement in one string.
    let row = a
        .shell_completions_line(110)
        .expect("the live row above the composer");
    assert_eq!(
        row, "  ! ls -la  ·  ~! ls -la --color  ·  ~! ls -la -R",
        "the history's plain and the model's marked"
    );
    // And it is on the screen, not merely computed.
    let screen = a.screen(110, 24).join("\n");
    assert!(screen.contains("~! ls -la --color"), "drawn: {screen}");
    // The mark never reaches the composer: a Tab fills the line itself.
    a.key(Key::Tab);
    assert_eq!(a.input(), "! ls -la --color", "the line itself, unmarked");
}

/// A suggestion only fills the composer. Nothing in the path submits: a Tab
/// replaces the line, and Enter - the operator's own key - is what sends it.
#[test]
fn a_suggestion_only_fills_the_composer_and_never_submits() {
    let mut a = app();
    shell_row(&mut a, 1, "u1", "user", operator_row("! ls -la"));
    typed(&mut a, "! git");
    a.key(Key::Tab);
    let (_, id) = the_one_ask(&mut a);
    model_answers(&mut a, &id, "! git", &["! git status"]);
    a.key(Key::Tab);
    assert_eq!(a.input(), "! git status");
    assert!(a.take_actions().is_empty(), "the Tab sent nothing");
    assert!(a.pending_prompts.is_empty(), "and nothing is held as sent");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::OperatorShell {
            line: "! git status".into()
        }),
        "Enter is still the operator's"
    );
}

/// The suggestion row is a SLOT, so the transcript does not move under the reader: a completion row
/// that came and went would take its line from the transcript and hand it back, once per appearance
/// while the reader types. What is pinned is the MOVE, not the row - hence a full screen's fixture.
#[test]
fn the_suggestions_are_in_the_bottom_edge_and_nothing_moves() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    // A command this session actually ran, so `! cargo` has a candidate and one character
    // further on - `! cargo x` - has none.
    shell_row(&mut a, 1, "u1", "user", operator_row("! cargo test 199"));
    for i in 0..30u64 {
        // Contiguous sequence numbers: a gap here is a resync notice in the middle of
        // the transcript, and this fixture wants the transcript and nothing else.
        let (seq, id, text) = (
            i + 2,
            format!("s.{i}"),
            format!("row {i} of the transcript"),
        );
        a.apply(ServerFrame::Event(env(
            seq,
            testing::appended(&id, "assistant"),
        )));
        a.record_item(
            &id,
            TranscriptItem::Assistant {
                text,
                tool_calls: Vec::new(),
                truncated: false,
            },
        );
    }
    let composer_at = |f: &[String]| {
        f.iter()
            .position(|l| l.contains('╭'))
            .expect("the composer's top edge")
    };
    let last_row_at = |f: &[String]| {
        f.iter()
            .position(|l| l.contains("row 29 of the transcript"))
            .expect("the newest line of the transcript")
    };
    let conversation = |f: &[String]| {
        f.iter()
            .filter(|l| l.contains(" of the transcript"))
            .count()
    };
    let near_the_composer = |f: &[String]| {
        let top = composer_at(f);
        f[top.saturating_sub(3)..].join("\n")
    };

    let bottom_edge = |f: &[String]| {
        f.iter()
            .find(|l| l.contains('╰'))
            .cloned()
            .expect("the composer's bottom edge")
    };
    let empty = a.screen(100, 24);
    let top = composer_at(&empty);

    // 1. Candidates - in the composer's bottom edge, and nothing above it moved.
    typed(&mut a, "! cargo");
    let candidates = a.screen(100, 24);
    assert!(
        bottom_edge(&candidates).contains("! cargo test 199"),
        "the suggestion is drawn in the bottom edge:\n{}",
        near_the_composer(&candidates)
    );
    assert_eq!(
        composer_at(&candidates),
        top,
        "typing a completable line moved the composer:\n{}",
        near_the_composer(&candidates)
    );
    assert_eq!(
        last_row_at(&candidates),
        last_row_at(&empty),
        "**typing a completable line moved the conversation** — the operator, 2026-10-08: \
             *\"when i type / this gray hint line appears and conversation jumps one line\"*:\n{}",
        near_the_composer(&candidates)
    );
    assert_eq!(conversation(&candidates), conversation(&empty));

    // 2. Dismissed - one character on, where nothing matches: the edge goes plain, and
    //    still nothing moves.
    typed(&mut a, " x");
    let dismissed = a.screen(100, 24);
    assert_eq!(composer_at(&dismissed), top);
    assert_eq!(last_row_at(&dismissed), last_row_at(&empty));
    assert!(
        !bottom_edge(&dismissed).contains("cargo"),
        "nothing to suggest, and the edge says nothing:\n{}",
        near_the_composer(&dismissed)
    );

    // 3. And back - the reader who goes on typing and then backspaces must not watch the
    //    page move either way.
    a.key(Key::Backspace);
    a.key(Key::Backspace);
    let again = a.screen(100, 24);
    assert_eq!(composer_at(&again), top, "{:#?}", near_the_composer(&again));
    assert_eq!(last_row_at(&again), last_row_at(&empty));
    assert!(
        bottom_edge(&again).contains("! cargo test 199"),
        "and the candidates are back in the edge:\n{}",
        near_the_composer(&again)
    );

    // The `/command` half is the same edge - the door the operator reported.
    a.set_composer("/se");
    let slash = a.screen(100, 24);
    assert_eq!(composer_at(&slash), top, "{:#?}", near_the_composer(&slash));
    assert_eq!(last_row_at(&slash), last_row_at(&empty));
    assert!(
        bottom_edge(&slash).contains("/sessions"),
        "the matches are in the edge:\n{}",
        near_the_composer(&slash)
    );

    // And the slot is still a completion: Tab fills the line from it and sends nothing, which is
    // what the layout change was not allowed to cost. The attach-time requests are drained first,
    // so what is asserted is that the Tab itself adds nothing to them.
    let _ = a.take_actions();
    a.set_composer("! cargo");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! cargo test 199", "Tab still completes");
    let actions = a.take_actions();
    assert!(actions.is_empty(), "and nothing was submitted: {actions:?}");
}

/// A bare `!` is an empty command and does nothing - the recogniser (`operator_shell_command`) says
/// so, the same rule the send refuses on. A `!` prefix, by contrast, matches the candidates that
/// start with it, newest first.
#[test]
fn a_bare_bang_is_an_empty_command_and_does_nothing() {
    let mut a = app();
    shell_row(
        &mut a,
        1,
        "u1",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![UserPart::Text {
                text: "! ls -la".into(),
            }],
        },
    );
    // `!` alone is an empty command: the recogniser says so, and the
    // completion does nothing, the way the send refuses it.
    typed(&mut a, "!");
    a.key(Key::Tab);
    assert_eq!(
        a.input(),
        "!",
        "a bare bang is an empty command and does nothing"
    );
    // A `!` prefix matches the candidates that start with it, newest first.
    a.set_composer("! ls");
    a.completion = None;
    a.key(Key::Tab);
    assert_eq!(a.input(), "! ls -la", "a ! prefix matches, newest first");
}

/// A `!` line with no history match leaves the text untouched and says
/// so in the notice, the way `complete_slash` does.
#[test]
fn a_bang_line_with_no_history_match_leaves_the_text_untouched() {
    let mut a = app();
    shell_row(
        &mut a,
        1,
        "u1",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![UserPart::Text {
                text: "! ls -la".into(),
            }],
        },
    );
    // `! git` matches nothing this session ran.
    typed(&mut a, "! git");
    a.key(Key::Tab);
    assert_eq!(a.input(), "! git", "no match, so nothing changed");
    assert!(a.notice.is_some(), "the refusal is said, not silent");
}

/// A prompt queued behind a re-seat says so: the daemon names the carry (`Filling`), so an untaken
/// prompt says what it waits behind while that runs and goes back to `queued` when it ends, rather
/// than sitting under a bare `queued` that reads like a daemon that stopped listening.
/// A prompt typed WHILE the carry runs leaves at once and rides the carry: one prefill for both.
#[test]
fn a_prompt_queued_behind_a_reseat_says_so() {
    let mut a = app();
    typed(&mut a, "pull");
    assert!(matches!(a.key(Key::Enter), Some(Action::Prompt(_))));
    let tick = |done: u64| SessionEvent::Filling {
        what: "re-seating: carrying the conversation onto the new prompt".into(),
        unit: "rows".into(),
        done,
        total: 971,
    };
    a.apply(ServerFrame::Event(env(1, tick(0))));
    let s = a.screen(100, 30).join("\n");
    assert!(s.contains("queued behind re-seating · pull"), "{s}");

    typed(&mut a, "and then push");
    assert!(
        matches!(a.key(Key::Enter), Some(Action::Prompt(_))),
        "R442: the line leaves the composer during a re-seat - it rides the carry instead of \
         waiting for a turn of its own"
    );
    assert_eq!(
        a.input(),
        "",
        "nothing is held back for the carry to finish"
    );
    let s = a.screen(100, 30).join("\n");
    assert!(s.contains("re-seating"), "{s}");
    assert!(
        !s.contains("still being imported"),
        "a re-seat is not an import: {s}"
    );
    assert!(
        s.contains("and then push"),
        "the line that left is on screen, waiting for the row the carry writes: {s}"
    );

    a.apply(ServerFrame::Event(env(2, tick(971))));
    let s = a.screen(100, 30).join("\n");
    assert!(s.contains("queued · pull"), "{s}");
    assert!(!s.contains("queued behind"), "{s}");
}

/// A slash line typed while a prompt waits on delivery leaves at once: `/models X` is the fix for
/// the very session a dead default breaks, so it is never queued behind the prompt. The prompt's
/// echo stands, and the slash line is not echoed as a prompt - it has no row to wait for. While the
/// daemon is still opening the session the verb is said to be on its way, because the line leaves the
/// composer and the answer is the open's; once the session is open nothing is said.
#[test]
fn a_slash_line_typed_behind_a_held_prompt_leaves_at_once() {
    use letibot_sessionlog::activity::{Activity, Waiting};
    let mut a = app();
    // A session with nothing stored, so no restore is in flight: the daemon is still opening, and the
    // wait this test is about is the prompt's own.
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    // The daemon is still opening: its boot's steps are running and nothing takes a command yet.
    a.apply(ServerFrame::Event(env(
        9,
        SessionEvent::Warning {
            code: "daemon_starting".into(),
            detail: "starting: resuming the session (971 rows)".into(),
            compaction: None,
        },
    )));
    assert!(a.daemon_opening(), "the premise: the daemon is opening");
    typed(&mut a, "pull");
    assert!(matches!(a.key(Key::Enter), Some(Action::Prompt(_))));
    // The daemon says the prompt is owed a turn nothing has taken yet.
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::ActivityChanged {
            activity: Activity::of(vec![Waiting::Delivery]),
        },
    )));
    let s = a.screen(100, 30).join("\n");
    assert!(s.contains("runs when the daemon has started · pull"), "{s}");
    assert!(s.contains("waiting on: delivery"), "{s}");

    a.notice = None;
    typed(&mut a, "/models glm/glm-5.3");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => assert_eq!(line, "models glm/glm-5.3"),
        other => panic!(
            "/models X behind a held prompt: {other:?} notice {:?} input {:?}",
            a.notice,
            a.input()
        ),
    }
    assert_eq!(a.input(), "", "the slash line left the composer");
    assert_eq!(
        a.pending_prompts,
        vec!["pull".to_string()],
        "the prompt is still queued"
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("still opening this session") && said.contains("before any prompt"),
        "said to be on its way, ahead of the prompt: {said}"
    );
    let s = a.screen(100, 30).join("\n");
    assert!(s.contains("runs when the daemon has started · pull"), "{s}");
    assert!(
        !s.contains("queued · /models"),
        "a slash line is not echoed: {s}"
    );

    // `/mode NAME` is the other verb the hub takes ahead of a prompt, and is said the same way.
    a.notice = None;
    typed(&mut a, "/mode writes-allowed");
    assert!(
        matches!(a.key(Key::Enter), Some(Action::Mode { name, .. }) if name == "writes-allowed"),
        "{:?}",
        a.input()
    );
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("still opening this session")),
        "the mode is said to be on its way too: {:?}",
        a.notice
    );

    // `/interrupt` is the tree's stop, and the hub takes it ahead of a prompt the same way.
    a.notice = None;
    typed(&mut a, "/interrupt");
    assert!(
        matches!(a.key(Key::Enter), Some(Action::Interrupt(_))),
        "{:?} notice {:?}",
        a.input(),
        a.notice
    );
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("still opening this session")),
        "the stop is said to be on its way too: {:?}",
        a.notice
    );

    // The open ends and the boot says so: a verb leaves the same way with nothing said, because the
    // answer is a moment out and not the open's length.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Warning {
            code: "daemon_started".into(),
            detail: "started: the daemon takes prompts now".into(),
            compaction: None,
        },
    )));
    assert!(!a.daemon_opening(), "the premise: the session is open");
    a.notice = None;
    typed(&mut a, "/models glm/glm-5.3");
    assert!(matches!(a.key(Key::Enter), Some(Action::Slash { .. })));
    assert!(
        a.notice.is_none(),
        "nothing to say once the session is open"
    );
}

/// A prompt held through a restore is told what it waits on. Before the daemon's first tick the status
/// row names the session and counts the rows with the head's own count; once the daemon ticks, its
/// progress form carries the row with its count and a bar; and when the fill completes the lane has
/// its ordinary words back. A bare `waiting on: delivery` is drawn at no point, and the echo names the
/// way out: `esc` drops the prompt, whose words stay in the composer's history.
#[test]
fn a_prompt_held_through_a_restore_is_told_what_it_waits_on_and_the_way_out() {
    use letibot_sessionlog::activity::{Activity, Waiting};
    let warn = |code: &str, detail: &str| SessionEvent::Warning {
        code: code.into(),
        detail: detail.into(),
        compaction: None,
    };
    let tick = |done: u64| SessionEvent::Filling {
        what: letibot_sessionlog::RESTORING_ROWS.into(),
        unit: "rows".into(),
        done,
        total: 971,
    };
    // The status row: the line directly above the composer's box, which is where the lane is
    // drawn - `app::tests::statusrow` is the same rule, and the box's own edges are not it.
    let row = |a: &mut App| {
        let s = a.screen(120, 30);
        let at = s
            .iter()
            .rposition(|l| l.trim_start().starts_with('╭'))
            .expect("the composer's box");
        s[at - 1].clone()
    };
    let mut a = app();
    // A daemon restarted into a session the store holds 971 rows of: the store's count on the brief,
    // and nothing in the snapshot. The boot's own step is said later, once the fill has finished,
    // because a transient on the status row takes the counts off it (see `status_row`'s ladder).
    let mut held = brief("s", "the rano session", false);
    held.stored_items = 971;
    a.apply(hello("s", vec![held], Hub::new("s").snapshot()));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::ActivityChanged {
            activity: Activity::of(vec![Waiting::Delivery]),
        },
    )));
    typed(&mut a, "pull");
    assert!(matches!(a.key(Key::Enter), Some(Action::Prompt(_))));

    // Before the daemon's first tick: none of the store's 971 rows is here, and that is the count.
    let r = row(&mut a);
    assert!(
        r.contains("restoring the rano session: 0 of 971 rows"),
        "{r}"
    );
    assert!(!r.contains("waiting on: delivery"), "{r}");
    let s = a.screen(120, 30).join("\n");
    assert!(
        s.contains("queued behind the restore · esc drops it · pull"),
        "{s}"
    );

    // The daemon ticks: its progress carries the row, with its own count, and the sentence is not
    // said twice beside it.
    a.apply(ServerFrame::Event(env(3, tick(411))));
    let r = row(&mut a);
    assert!(r.contains("Restoring the stored conversation"), "{r}");
    assert!(r.contains("411/971 rows"), "{r}");
    assert!(!r.contains("waiting on: delivery"), "{r}");
    assert!(
        !r.contains("restoring the rano session"),
        "one sentence for one wait: {r}"
    );
    a.apply(ServerFrame::Event(env(4, tick(822))));
    assert!(row(&mut a).contains("822/971 rows"), "the count moves");

    // The walk ends: the last tick, a stored row landing as the daemon appends them, and the boot's
    // own step - the lane has its ordinary words back, the boot's among them until it says it started.
    a.apply(ServerFrame::Event(env(5, tick(971))));
    a.apply(ServerFrame::Event(env(
        6,
        testing::appended("s.0", "assistant"),
    )));
    a.apply(ServerFrame::Event(env(
        8,
        warn(
            "daemon_starting",
            "starting: resuming the session (971 rows)",
        ),
    )));
    let r = row(&mut a);
    assert!(r.contains("waiting on: delivery"), "{r}");
    assert!(!r.contains("estoring"), "the restore is over: {r}");
    let s = a.screen(120, 30).join("\n");
    assert!(
        s.contains("queued — runs when the daemon has started · pull"),
        "{s}"
    );
    assert!(!s.contains("esc drops it"), "{s}");
    a.apply(ServerFrame::Event(env(
        7,
        warn("daemon_started", "started: the daemon takes prompts now"),
    )));
    assert!(
        a.screen(120, 30).join("\n").contains("queued · pull"),
        "and then the plain queue"
    );

    // The way out: esc drops the prompt out of the lane, and its words are not lost.
    assert_eq!(a.key(Key::Esc), Some(Action::WithdrawPrompts));
    assert!(a.pending_prompts.is_empty(), "nothing is held any more");
    let s = a.screen(120, 30).join("\n");
    assert!(!s.contains("queued ·"), "{s}");
    assert!(
        s.contains("dropped the queued prompt — it will not run"),
        "said, with where the words went: {s}"
    );
    a.key(Key::Up);
    assert_eq!(a.input(), "pull", "Up recalls the words");

    // While a turn runs, esc keeps its own act: the prompt stays in the lane.
    a.key(Key::CtrlC);
    assert_eq!(a.input(), "", "ctrl-c cleared the composer");
    typed(&mut a, "and push");
    assert!(matches!(a.key(Key::Enter), Some(Action::Prompt(_))));
    a.apply(ServerFrame::Event(env(
        8,
        SessionEvent::ActivityChanged {
            activity: Activity::of(vec![Waiting::Turn]),
        },
    )));
    assert_eq!(a.key(Key::Esc), None, "the first press arms the interrupt");
    assert_eq!(
        a.pending_prompts,
        vec!["and push".to_string()],
        "a running turn's esc is not the lane's"
    );
}

/// A prompt typed while the daemon is still starting says it runs once the daemon has started,
/// not "took ages and showed nothing but the queued prompt". The boot's
/// steps are a line on the tail, never rows; `daemon_started` takes both away.
#[test]
fn a_prompt_typed_while_the_daemon_boots_says_it_runs_once_started() {
    let mut a = app();
    let warn = |code: &str, detail: &str| SessionEvent::Warning {
        code: code.into(),
        detail: detail.into(),
        compaction: None,
    };
    a.apply(ServerFrame::Event(env(
        1,
        warn("daemon_starting", "starting: loading the vocabulary"),
    )));
    typed(&mut a, "pull");
    assert!(matches!(a.key(Key::Enter), Some(Action::Prompt(_))));
    let s = a.screen(120, 30).join("\n");
    assert!(s.contains("daemon starting: loading the vocabulary"), "{s}");
    assert!(s.contains("runs when the daemon has started"), "{s}");
    a.apply(ServerFrame::Event(env(
        2,
        warn(
            "daemon_starting",
            "starting: resuming the session (971 rows)",
        ),
    )));
    let s = a.screen(120, 30).join("\n");
    assert!(s.contains("resuming the session (971 rows)"), "{s}");
    assert!(
        !s.contains("loading the vocabulary"),
        "one step at a time: {s}"
    );
    a.apply(ServerFrame::Event(env(
        3,
        warn("daemon_started", "started: the daemon takes prompts now"),
    )));
    let s = a.screen(120, 30).join("\n");
    assert!(!s.contains("daemon starting"), "{s}");
    assert!(!s.contains("runs when the daemon has started"), "{s}");
    assert!(
        !s.contains("takes prompts now"),
        "the steps are not rows: {s}"
    );
    assert!(s.contains("queued · pull"), "{s}");
}

/// The daemon's command files are offered by Tab with their description, listed on `/help`, and
/// a typed `/review foo` leaves as the daemon's slash line.
#[test]
fn command_files_complete_list_and_send() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::DAEMON_COMMANDS_KEY.into(),
            value: "review,standup".into(),
            source: "command files".into(),
            editable: String::new(),
            choices: vec!["PATH - review a change".into(), "Write the standup.".into()],
            tools: Vec::new(),
        }],
    });
    let names = a.command_names();
    assert!(
        names
            .iter()
            .any(|(n, h)| n == "review" && h == "PATH - review a change"),
        "{names:?}"
    );
    typed(&mut a, "/revi");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/review");
    let help = crate::ui::panes::help::help_lines_with(
        &a.cfg,
        200,
        &a.key_overrides,
        &a.daemon_commands(),
    )
    .join("\n");
    assert!(help.contains("/standup"), "{help}");
    assert!(help.contains("review a change (command file)"), "{help}");
    typed(&mut a, " foo");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => assert_eq!(line, "review foo"),
        other => panic!("{other:?}"),
    }
}

/// A verb neither the head nor its table knows still leaves as the daemon's line, which answers it.
#[test]
fn an_unknown_verb_is_sent_to_the_daemon() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::DAEMON_VERBS_KEY.into(),
            value: "auto-compact,boundary,clear,default-model,effort,flowy,fork,gate,job,listen,login,models,monitor,nag,note,permissions,prune,queue,shadow,supervise,tools".into(),
            source: "default".into(),
            editable: String::new(),
            choices: Vec::new(),
            tools: Vec::new(),
        }],
    });
    for verb in ["nonesuch", "mcp", "mc", "m"] {
        typed(&mut a, &format!("/{verb}"));
        match a.key(Key::Enter) {
            Some(Action::Slash { line }) => assert_eq!(line, verb),
            other => panic!(
                "/{verb}: {other:?} notice {:?} input {:?}",
                a.notice,
                a.input()
            ),
        }
    }
}

/// A compaction folds old rows away, and their prompts keep their place in the list Up walks: the
/// newest row is still the first Up, not a prompt from before the fold.
#[test]
fn up_walks_the_rows_before_what_a_compaction_folded_away() {
    let mut a = app();
    shell_row(&mut a, 1, "u0", "user", operator_row("yesterday's prompt"));
    shell_row(&mut a, 3, "u1", "user", operator_row("this morning"));
    a.refresh_prompt_history();
    a.items.retain(|r| r.item_id != "u0");
    shell_row(&mut a, 5, "u2", "user", operator_row("just now"));
    a.refresh_prompt_history();
    a.refresh_prompt_history();
    assert_eq!(
        a.editor.history(),
        ["yesterday's prompt", "this morning", "just now"],
        "oldest first, as the editor walks it from the end"
    );
}

/// A line typed while the model is still reading the prompt is asked at once, so it is drawn `sent`.
/// The first output closes that window: a line nothing has taken by then is `queued` again.
#[test]
fn a_line_typed_in_the_prefill_is_drawn_sent_and_never_queued() {
    for width in [80, 200] {
        let mut a = app();
        a.apply(hello(
            "s",
            vec![brief("s", "one", false)],
            Hub::new("s").snapshot(),
        ));
        echoes(&mut a, letibot_sessionlog::FEATURE_PREFILL_STEER);
        a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
        a.apply(ServerFrame::Event(env(2, testing::progress("t1"))));
        typed(&mut a, "and name the largest");
        assert!(matches!(a.key(Key::Enter), Some(Action::Prompt(_))));
        let s = a.screen(width, 24).join("\n");
        assert!(s.contains("sent · and name the largest"), "{width}: {s}");
        assert!(!s.contains("queued"), "{width}: {s}");

        a.apply(ServerFrame::Event(env(3, testing::reasoning("t1", "so"))));
        let s = a.screen(width, 24).join("\n");
        assert!(s.contains("queued · and name the largest"), "{width}: {s}");
    }
}

/// A daemon that did not say it cuts a prefill holds the line for the boundary, and the queue lane is
/// a wait the person asked for: neither is drawn `sent`.
#[test]
fn an_older_daemons_line_and_a_tab_line_stay_queued_in_the_prefill() {
    let start = |features: &[&str]| {
        let mut a = app();
        a.apply(hello(
            "s",
            vec![brief("s", "one", false)],
            Hub::new("s").snapshot(),
        ));
        a.apply(ServerFrame::Features {
            accepted: features.iter().map(|f| f.to_string()).collect(),
        });
        a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
        typed(&mut a, "and name the largest");
        a
    };
    let mut old = start(&[]);
    old.key(Key::Enter);
    let s = old.screen(100, 24).join("\n");
    assert!(s.contains("queued · and name the largest"), "{s}");

    let mut tab = start(&[
        letibot_sessionlog::FEATURE_PREFILL_STEER,
        letibot_sessionlog::FEATURE_QUEUE_PROMPT,
    ]);
    tab.key(Key::Tab);
    let s = tab.screen(100, 24).join("\n");
    assert!(s.contains("queued for after this turn"), "{s}");
}
