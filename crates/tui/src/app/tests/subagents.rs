//! Subagents: the pane, the tree, a child's output.

use super::*;

/// A card that is a subagent's call says so and names the child: a child has no head, so its card
/// arrives on this session's screen, and the question and the ladder are the same either way - the
/// clause is the only thing that says whose call it is.
#[test]
fn the_card_says_when_the_call_is_a_subagents_and_names_it() {
    use letibot_sessionlog::event::{OptionKind, SubagentAsk};
    let a = app();

    // This session's own call: no clause at all. A `None` that still drew a line would be
    // furniture on every ordinary card.
    let mine = decision_with(&[OptionKind::AllowOnce, OptionKind::RejectOnce]);
    let drawn = a.decision_lines(&mine, 100).join("\n");
    assert!(!drawn.contains("a subagent's call"), "{drawn}");

    let mut child = decision_with(&[OptionKind::AllowOnce, OptionKind::RejectOnce]);
    child.subagent = Some(SubagentAsk {
        handle: "s-sub-3".into(),
        task: "count the rows the store never reads".into(),
        root: "s-root".into(),
        ..Default::default()
    });
    let drawn = a.decision_lines(&child, 100).join("\n");
    // The handle - what `task_result` collects by and what a head attaches to - and the
    // task, so two children of one session are told apart.
    assert!(drawn.contains("a subagent's call — s-sub-3"), "{drawn}");
    assert!(
        drawn.contains("count the rows the store never reads"),
        "{drawn}"
    );
    // Above the ladder, so it is read on the same pass of the eye as the question:
    // under the wall it would be read after the answer was already chosen.
    let clause = drawn.find("a subagent's call").unwrap();
    let ladder = drawn.find("Allow once").unwrap();
    assert!(clause < ladder, "{drawn}");
    // In the faint register, like every other clause on this card. Checked on a head that
    // emits colour, since these layout tests deliberately do not.
    let painted = App::new(RenderConfig {
        width: 100,
        color: true,
        ..RenderConfig::default()
    });
    let line = painted
        .decision_lines(&child, 100)
        .into_iter()
        .find(|l| l.contains("a subagent's call"))
        .expect("the row");
    assert!(line.contains(sgr::DIM), "not in the dim register: {line:?}");
    // A child whose task the daemon never sent draws the handle alone, rather than a
    // dangling separator after it.
    let mut bare = decision_with(&[OptionKind::AllowOnce, OptionKind::RejectOnce]);
    bare.subagent = Some(SubagentAsk {
        handle: "s-sub-4".into(),
        task: String::new(),
        root: "s-root".into(),
        ..Default::default()
    });
    let drawn = a.decision_lines(&bare, 100).join("\n");
    assert!(drawn.contains("a subagent's call — s-sub-4"), "{drawn}");
    assert!(
        !drawn.contains("— s-sub-4 ·"),
        "a task nobody sent was invented: {drawn}"
    );
}

/// A child `job_kill` reached is drawn as STOPPING, and it is not one of the running
/// children - the two facts a head owed the caller that was told `running` about a copy and a boot
/// being torn down.
#[test]
fn a_stopping_child_is_drawn_as_stopping_and_is_not_counted_as_running() {
    let mut a = app();
    let spawn = |state: &str, id: &str| {
        ServerFrame::Event(env(
            1,
            SessionEvent::Subagent {
                subagent_id: id.into(),
                state: state.into(),
                prompt: "carry the nightly".into(),
                role: "coder".into(),
                task: String::new(),
                model: String::new(),
                answer: None,
                slug: "night-lubuntu1".into(),
            },
        ))
    };
    a.apply(spawn("opening", "s-sub-open"));
    a.apply(spawn("opening", "s-sub-two"));
    assert_eq!(two_running_children(&a), 2, "two opening children");
    // The daemon's own word, for one of them.
    a.apply(spawn("stopping", "s-sub-open"));
    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-open")
        .expect("the row");
    assert_eq!(row.state, "stopping");
    assert!(row.is_stopping());
    assert!(!row.is_finished(), "it has not ended yet");
    assert_eq!(
        two_running_children(&a),
        1,
        "a stopping child counted as a running subagent"
    );
    // The pane says the word: rano's table has no mark for it, so the row carries it as the line
    // under the child.
    a.key(Key::CtrlG);
    let screen = a.screen(110, 30).join("\n");
    assert!(
        screen.contains("stopping"),
        "the pane never says it: {screen}"
    );
}

/// What the composer's top edge counts as running subagents: the one predicate `box_top` uses, read
/// here so a test of the count cannot drift from it.
fn two_running_children(a: &App) -> usize {
    a.subagents
        .iter()
        .filter(|s| !s.is_finished() && !s.is_queued() && !s.is_stopping())
        .count()
}

/// The other half of the row `job_kill` leaves. `stopping` is not an ending, and this head moves a
/// row out of the running set only on a finished state - so the pair the daemon now sends, `stopping`
/// at the stop and `failed` at the child's thread's exit, has to be taken as one row that ENDS. No
/// rule of the head's own needed changing: this pins that it takes the pair, keeps what the earlier
/// rows said (an empty field on an event is silence, not an erasure), and files the child under
/// `finished` rather than leaving it marked as winding down.
#[test]
fn a_stopped_child_moves_under_finished_when_the_daemon_says_the_ending() {
    let mut a = app();
    // The daemon's own shape: the running row carries the role and the task, and every later word
    // about this child says only what moved - an empty field is silence, not an erasure.
    let say = |state: &str, words: &str, role: &str, task: &str| {
        ServerFrame::Event(env(
            1,
            SessionEvent::Subagent {
                subagent_id: "s-sub-wind".into(),
                state: state.into(),
                prompt: words.into(),
                role: role.into(),
                task: task.into(),
                model: String::new(),
                answer: None,
                slug: "wind-down".into(),
            },
        ))
    };
    a.apply(say(
        "running",
        "wind down the batch",
        "coder",
        "wind down the batch",
    ));
    assert_eq!(two_running_children(&a), 1, "one child, working");
    // `job_kill` reached it: the row says so, and it is neither running nor over.
    a.apply(say("stopping", "", "", ""));
    assert_eq!(
        two_running_children(&a),
        0,
        "a stopping child is not a running one"
    );
    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-wind")
        .expect("the row");
    assert!(!row.is_finished(), "`stopping` is not an ending");
    // The daemon's second word, at the child's thread's exit: the stop's words, and every other
    // field empty - silence about those fields, which is how the row keeps what it had.
    a.apply(say(
        "failed",
        "stopped by `job_kill` — this is not an answer",
        "",
        "",
    ));
    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-wind")
        .expect("the row");
    assert_eq!(row.state, "failed");
    assert!(row.is_finished(), "the terminal word did not end the row");
    assert!(!row.is_stopping());
    assert_eq!(two_running_children(&a), 0);
    assert_eq!(
        row.task, "wind down the batch",
        "the row lost what it was for"
    );
    assert_eq!(row.slug, "wind-down", "the row lost its name");
    a.key(Key::CtrlG);
    let screen = a.screen(110, 30).join("\n");
    assert!(
        screen.contains("finished (1)"),
        "the ended child is not filed under finished: {screen}"
    );
    assert!(
        !screen.contains("stopping"),
        "the pane still says `stopping` for a child that ended: {screen}"
    );
}

#[test]
fn ctrl_g_opens_the_subagent_tree_and_esc_closes_it() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    // A spawn that the head saw. The running count lives in the pane  -
    // the composer's border does not repeat it, and that border is plain.
    assert_eq!(a.subagents.len(), 1);

    a.key(Key::CtrlG);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("subagents"), "{screen}");
    assert!(screen.contains("summarize ~/bin/letibot"), "{screen}");
    assert!(screen.contains("running"), "{screen}");

    a.key(Key::Esc);
    assert!(!a.is_open(Surface::Subagents));
}

/// A fresh head rebuilds the subagent pane AND the count from the daemon's own session list, with
/// no spawn event: `SessionEvent::Subagent` carries one child, so it cannot re-list an earlier
/// generation, and `SessionBrief::parent_session_id` is the durable half every `Hello` carries.
#[test]
fn a_fresh_head_rebuilds_the_subagent_rows_and_the_count_from_the_session_list() {
    let mut a = app();
    // Not one `Subagent` event is applied anywhere in this test.
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));

    // The children, in the daemon's order, and neither the stranger's child nor the
    // parent's own row.
    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, vec!["s-sub-1", "s-sub-2"], "{ids:?}");

    // The count, which is the same defect: `running` is the list's own fact about
    // whether a turn is generating in that session right now.
    let screen = a.screen(100, 24);
    let row = screen
        .iter()
        .find(|l| l.contains("subagent"))
        .expect("the count is on the screen");
    assert!(row.contains("1 subagent running"), "{row}");

    // The pane, with the subtask the daemon named it by.
    a.key(Key::CtrlG);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("find the bug in the reader"), "{screen}");
    assert!(screen.contains("running"), "{screen}");
    assert!(
        !screen.contains("someone else's child"),
        "another conversation's child is in this session's tree:\n{screen}"
    );
    // The finished child is folded, and the pane says how many - the group the operator
    // asked for. `s-sub-2` is `running: false` in the list, so it is a finished row.
    assert!(screen.contains("finished (1)"), "{screen}");
    assert!(
        !screen.contains("audit the store"),
        "a finished child is drawn though its group is folded:\n{screen}"
    );
    // And the state word is not invented. The list says whether a turn is generating;
    // it says nothing about how a settled child ended, so the row this head did not watch
    // says so rather than claiming `done` - unfolded, where a `done` would be a lie.
    a.key(Key::Down);
    a.key(Key::Enter);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("audit the store"), "{screen}");
    assert!(screen.contains("state unknown"), "{screen}");
}

/// A session with a shadow and one child has ONE row in this pane: the child. A shadow is not a
/// subagent - it has no tools, no turns and nothing to continue - but its row hangs off the session
/// it watches by the same parent edge a `task` child's does, so the pane was listing it beside the
/// real child and under `finished`. Its facts are on the header's shadow segment, where they were.
#[test]
fn a_sessions_shadow_is_not_one_of_its_subagents() {
    let mut a = app();
    let mut watched = brief("s-habr", "the habr article", false);
    // The daemon's brief for the running shadow, which is what the header reads.
    watched.shadow = Some(letibot_sessionlog::ShadowBrief {
        session_id: "s-habr-shadow".into(),
        jobs: vec!["turn_end on".into(), "during paused".into()],
        model: "deepseek-flash".into(),
        last_verdict: Some("turn_end: owed".into()),
        ..Default::default()
    });
    // The shadow's own row: the store's two words and the parent edge.
    let mut shadow = brief("s-habr-shadow", "shadow · turn_end on", false);
    shadow.parent_session_id = Some("s-habr".into());
    shadow.origin = letibot_sessionlog::SessionOrigin::Shadow;
    shadow.role = letibot_sessionlog::SHADOW_SEAT.into();
    // And a real child of the same session, whose seat the spawn chose.
    let mut child = brief("s-sub-1", "read the repo", true);
    child.parent_session_id = Some("s-habr".into());
    child.role = "explore".into();
    a.apply(hello(
        "s-habr",
        vec![watched, shadow, child],
        Hub::new("s-habr").snapshot(),
    ));

    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, vec!["s-sub-1"], "one child, and no shadow: {ids:?}");
    a.key(Key::CtrlG);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("read the repo"), "{screen}");
    // The shadow's own title is what the row drew - the header's segment says `shadow: armed`,
    // which is the one place it belongs.
    assert!(
        !screen.contains("turn_end on"),
        "the shadow's row is in the subagents pane:\n{screen}"
    );
    // And the shadow is still said, where everything else about this session is said.
    assert!(
        screen.contains("shadow: armed"),
        "the header's shadow segment is gone:\n{screen}"
    );
    let (marker, _) = a.shadow_marker().expect("the header's shadow segment");
    assert_eq!(marker, "shadow: armed", "{marker}");
}

/// The same test on the other mark a review carries: a gatekeeper's run parented to this session is
/// not one of its subagents either, whether it is known by its seat or by the brief its title was
/// cut from - and a real child beside it is still drawn.
#[test]
fn a_gatekeeper_run_parented_here_is_not_a_subagent() {
    let mut a = app();
    let mut seated = brief("s-gk-0", "a review", false);
    seated.parent_session_id = Some("s-habr".into());
    seated.role = letibot_sessionlog::GATEKEEPER_SEAT.into();
    // A row from before the seat was written: the title is the only mark it carries.
    let mut titled = brief("s-gk-1", "You are the gatekeeper. a review", false);
    titled.parent_session_id = Some("s-habr".into());
    let mut child = brief("s-sub-1", "read the repo", true);
    child.parent_session_id = Some("s-habr".into());
    child.role = "coder".into();
    a.apply(hello(
        "s-habr",
        vec![
            brief("s-habr", "the habr article", false),
            seated,
            titled,
            child,
        ],
        Hub::new("s-habr").snapshot(),
    ));
    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["s-sub-1"],
        "no reviewer, and the child is kept: {ids:?}"
    );
}

/// After a daemon restart the pane says how each child ended, from the store, and in words rather
/// than markdown: the `Subagent` event lived in the parent's memory and went with the daemon,
/// while the child's stored conversation still has a last row to answer with - or not.
#[test]
fn a_rebuilt_child_says_how_its_stored_conversation_ended() {
    use letibot_sessionlog::StoredEnd;
    let child = |id: &str, title: &str, live: bool, end: Option<StoredEnd>| {
        let mut b = brief(id, title, false);
        b.parent_session_id = Some("s".into());
        b.live = live;
        b.stored_end = end;
        b
    };
    let family = vec![
        brief("s", "parent", false),
        child(
            "s-sub-answered",
            "**Fix the pane.** The `[?]` rows",
            false,
            Some(StoredEnd::Answered {
                first_line: "Done. **Report:**".into(),
            }),
        ),
        child(
            "s-sub-cut",
            "cut off by a restart",
            false,
            Some(StoredEnd::MidTurn),
        ),
        child(
            "s-sub-parked",
            "parked on its own job",
            true,
            Some(StoredEnd::MidTurn),
        ),
    ];
    let mut a = app();
    a.apply(hello("s", family, Hub::new("s").snapshot()));
    a.key(Key::CtrlG);
    a.key(Key::Enter);
    let screen = a.screen(120, 30).join("\n");
    assert!(screen.contains("finished (3)"), "{screen}");
    assert!(
        screen.contains("[x] Fix the pane. The [?] rows"),
        "an answered child is done, and its title is words:\n{screen}"
    );
    assert!(
        screen.contains("done · Done. Report:"),
        "the answer is the subtitle, in words:\n{screen}"
    );
    assert!(
        screen.contains("stopped mid-turn"),
        "a child cut off in a session the daemon no longer holds says so:\n{screen}"
    );
    // A live child between rounds is not called stopped: its last row is a result because
    // it is waiting on something, and the list's `running: false` is not an ending.
    let parked = screen
        .lines()
        .skip_while(|l| !l.contains("parked on its own job"))
        .nth(1)
        .unwrap_or_default();
    assert!(parked.contains("state unknown"), "{parked}\n{screen}");
    assert!(
        !screen.contains("**"),
        "markdown markers in the pane:\n{screen}"
    );
}

/// The one that is running is at the TOP of the pane, not below the fold. It is not a delay: the
/// daemon publishes `opening` at the spawn, so the row is on the wire at once, and it landed below
/// the fold because a watched spawn is appended after the durable rows.
#[test]
fn the_running_subagent_is_drawn_above_the_folded_finished_ones() {
    let mut a = app();
    let mut fam = vec![brief("s", "parent", false)];
    for i in 0..26 {
        let mut b = brief(&format!("s-sub-{i:02}"), &format!("finished {i}"), false);
        b.parent_session_id = Some("s".into());
        fam.push(b);
    }
    a.apply(hello("s", fam, Hub::new("s").snapshot()));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-run".into(),
            state: "running".into(),
            prompt: "the one that is running".into(),
            role: "coder".into(),
            task: "the one that is running".into(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    let screen = a.screen(214, 60);
    let joined = screen.join("\n");
    assert!(joined.contains("the one that is running"), "{joined}");
    assert!(joined.contains("finished (26)"), "{joined}");
    // At the TOP - the running child's row is above the group row, so it is the first
    // thing on the pane rather than the twenty-seventh.
    let run_at = screen
        .iter()
        .position(|l| l.contains("the one that is running"))
        .expect("the running child's row");
    let fold_at = screen
        .iter()
        .position(|l| l.contains("finished (26)"))
        .expect("the group row");
    assert!(
        run_at < fold_at,
        "the running child is below the fold:\n{joined}"
    );
    // And the finished ones are not drawn, which is what makes the whole list fit.
    assert!(!joined.contains("finished 25"), "{joined}");
}

/// The acceptance test: Enter into a subagent, then a single Esc back up to the subagents list -
/// one keystroke down, one up, the parent's list on the screen when you land, and the label saying
/// whose child you were in while you were there.
#[test]
fn enter_into_a_subagent_and_one_esc_goes_back_up_to_the_list_it_came_from() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.key(Key::CtrlG);

    // Down a level: Enter IS the view of the child - the plain `Switch`, which cannot open a
    // session it is only looking at.
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-1".into())));
    assert!(
        !a.is_open(Surface::Subagents),
        "switching closes the pane it was opened from"
    );
    a.apply(hello("s-sub-1", a_family(), Hub::new("s-sub-1").snapshot()));
    assert_eq!(a.session_id, "s-sub-1");
    assert!(
        a.subagents.is_empty(),
        "a subagent's own session shows its own children, not its parent's"
    );
    // And the COUNT is the same list, which is the reason the clear exists: a carried row put
    // `1 subagent running` on the composer of the very subagent being looked at. The rebuild is
    // filtered by `parent_session_id`, so a head standing in the child draws none of them.
    let screen = a.screen(100, 24).join("\n");
    assert!(
        !screen.contains("subagent running"),
        "the parent's running child is counted on the child's own composer:\n{screen}"
    );

    // The ONE piece of info: this is a subagent, and whose. On the row that already
    // names the session - the header - and nothing else added anywhere.
    assert!(
        screen.contains("subagent of parent"),
        "the header does not say whose child this is:\n{screen}"
    );

    // And one Esc goes back up, to the parent, with the list open.
    assert_eq!(
        a.key(Key::Esc),
        Some(Action::Switch("s".into())),
        "a single Esc did not climb out of the subagent"
    );
    assert!(
        a.is_open(Surface::Subagents),
        "esc goes up TO the subagents list"
    );

    // The parent's `Hello` - which is what a switch is answered with - carries the
    // list, so the pane and the count are rebuilt rather than wait for an event.
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    assert_eq!(a.session_id, "s");
    assert_eq!(a.subagents.len(), 2, "the list is back");
    assert_eq!(
        a.subagents[a.subagents_sel].session_id, "s-sub-1",
        "the cursor is not on the child this head came out of"
    );
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("find the bug in the reader"), "{screen}");
    assert!(screen.contains("1 subagent running"), "{screen}");
}

/// `M` on a child: the switch into it, and THEN its model card. The card lists, prices and addresses
/// the session the head is seated in, so it cannot be drawn over the parent — there it would offer to
/// move the parent's model while saying it was the child's. The ask is therefore held across the
/// switch and spent by the `Hello` that lands in the child.
#[test]
fn m_in_the_subagents_pane_switches_into_the_child_and_offers_its_models() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.key(Key::CtrlG);

    assert_eq!(
        a.key(Key::Char('M')),
        Some(Action::Switch("s-sub-1".into()))
    );
    assert_eq!(
        a.model_card_for.as_deref(),
        Some("s-sub-1"),
        "the ask has to outlive the switch it waits for"
    );
    assert!(a.pick.is_none(), "a card was drawn over the parent");
    assert!(
        !a.is_open(Surface::Subagents),
        "the pane closes the way Enter closes it"
    );

    // The child's `Hello` is the answer to the switch, and the first moment a card about this
    // session can be built at all.
    a.apply(hello("s-sub-1", a_family(), Hub::new("s-sub-1").snapshot()));
    assert_eq!(a.session_id, "s-sub-1");
    assert_eq!(a.pick, Some(Pick::Model), "the card did not open");
    assert!(
        a.queued.contains(&Action::Settings),
        "the card opened without asking the daemon for the rows it lists: {:?}",
        a.queued
    );
    assert!(a.model_card_for.is_none(), "the ask is spent, not carried");
    // Aimed at THIS child, not at the children it might spawn: the scope the card opens on is the
    // difference between moving this session and moving a whole family.
    assert_eq!(
        a.model_scope,
        ModelScope::Conversation,
        "the card opened on the wrong scope"
    );
}

/// The ask is for ONE child. A `Hello` that seats this head somewhere else — the switch refused, a
/// reconnect that landed elsewhere — spends it and opens nothing, because a card about a session the
/// head is not in is a card about nobody.
#[test]
fn a_model_ask_held_across_a_switch_is_spent_by_a_hello_for_another_session() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.key(Key::CtrlG);
    assert_eq!(
        a.key(Key::Char('M')),
        Some(Action::Switch("s-sub-1".into()))
    );

    a.apply(hello("s-other", a_family(), Hub::new("s-other").snapshot()));
    assert_eq!(a.session_id, "s-other");
    assert!(
        a.pick.is_none(),
        "a card opened over a session nobody asked about"
    );
    assert!(a.model_card_for.is_none(), "the ask was kept alive");
}

/// Esc's other meanings inside a subagent, and the two it gave up: the descent arm sits below every
/// arm that already owns Esc, so a pane closes, a half-typed line keeps Esc for the composer, and
/// an open decision keeps it away from the tree.
#[test]
fn esc_keeps_every_other_meaning_it_has_while_inside_a_subagent() {
    // A pane on the screen owns Esc - its own footer says `esc closes`, and it wins.
    let mut a = inside_a_subagent();
    a.key(Key::CtrlG);
    assert_eq!(a.key(Key::Esc), None);
    assert!(!a.is_open(Surface::Subagents), "esc closed the pane");
    assert_eq!(
        a.session_id, "s-sub-1",
        "esc also switched out of the session"
    );

    // A half-typed line goes up WITH the operator - Esc is not kept for the composer,
    // which would arm the interrupt, and the next Esc stop the child the operator was only
    // leaving. The composer is the head's, so the draft is still there above.
    let mut a = inside_a_subagent();
    a.clock(1_000);
    a.key(Key::Char('x'));
    assert_eq!(a.key(Key::Esc), Some(Action::Switch("s".into())));
    assert_eq!(a.editor.text(), "x", "the draft goes up with the operator");

    // A decision on the screen keeps the operator in the child - said, and NOT armed: a
    // second Esc there interrupts nothing.
    let mut a = inside_a_subagent();
    a.clock(1_000);
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    a.open.push(decision_with(&[
        letibot_sessionlog::event::OptionKind::AllowOnce,
    ]));
    // The first Esc is the way back to the prompt, the second puts the card away and the third is
    // kept from leaving with it unanswered - and none of them arms the interrupt.
    assert_eq!(a.key(Key::Esc), None);
    assert_eq!(a.open.len(), 1, "still up, the composer's keys");
    assert_eq!(a.key(Key::Esc), None);
    assert_eq!(a.session_id, "s-sub-1");
    assert!(a.open.is_empty() && a.away.len() == 1, "put away");
    a.clock(1_100);
    assert_eq!(a.key(Key::Esc), None);
    assert_eq!(a.session_id, "s-sub-1");
    let screen = a.screen(120, 30).join("\n");
    // In the status row after the turn's clock, cut there and whole in the notice.
    assert!(screen.contains("a decision put away"), "{screen}");
    let notice = a.notice.clone().unwrap_or_default();
    assert!(notice.contains("answer it, then esc goes up"), "{notice}");
    a.clock(1_200);
    assert_eq!(a.key(Key::Esc), None);
    assert!(
        !a.take_actions()
            .iter()
            .any(|x| matches!(x, Action::Interrupt(_))),
        "two Escs in a subagent interrupted it"
    );

    // And a conversation at the top of the tree has no parent to go to, so Esc is
    // exactly what it was there - the arm cannot fire at all.
    let mut a = app();
    a.clock(1_000);
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    assert!(a.parent_session().is_none());
    assert_eq!(a.key(Key::Esc), None, "one press arms, it does not fire");
    assert!(a.hint_bar(120).contains("again"), "{}", a.hint_bar(120));
}

/// The conflict, pinned rather than taken in silence: inside a subagent one Esc goes up, so Esc-Esc
/// no longer interrupts that child there. The child's turn is still interruptible with
/// `/interrupt`, and from the parent with `job_kill`.
#[test]
fn esc_inside_a_busy_subagent_goes_up_and_the_pair_does_not_interrupt_it_there() {
    let mut a = inside_a_subagent();
    a.clock(1_000);
    // The child is mid-turn, which is the state the pair exists for.
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    assert!(a.turn_busy(), "the child is not busy, so this pins nothing");
    assert_eq!(a.key(Key::Esc), Some(Action::Switch("s".into())));
    // The second press lands in the parent, where there is no pair to fire: the editor
    // arms and nothing is interrupted.
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    assert_eq!(a.key(Key::Esc), None);
    assert!(
        !a.take_actions()
            .iter()
            .any(|a| matches!(a, Action::Interrupt(_))),
        "the pair interrupted a session the operator had already left"
    );
}

/// ctrl-s inside a subagent is its family: the parent and its siblings, drawn as the tree it
/// already is. The siblings are shown whatever the collapse state says, because a family view
/// whose members were folded away would be a list of one row.
#[test]
fn ctrl_s_inside_a_subagent_lists_the_parent_and_its_siblings() {
    let mut a = inside_a_subagent();
    // The drawn list is the one the keys read: the layer's rows, in drawing order.
    a.key(Key::CtrlS);
    let shown: Vec<(&str, usize)> = a
        .picker_rows()
        .iter()
        .filter_map(|r| {
            r.session
                .map(|i| (a.sessions[i].session_id.as_str(), r.depth))
        })
        .collect();
    assert_eq!(
        shown,
        vec![("s", 0), ("s-sub-1", 1), ("s-sub-2", 1)],
        "{shown:?}"
    );
    // Nothing was folded open and the siblings are on the list anyway.
    assert!(a.picker_folds.is_empty());
    // And the screen says the same thing the enumeration does - one list, read by the
    // drawings and by the keys.
    let screen = a.screen(100, 30).join("\n");
    assert!(screen.contains("parent"), "{screen}");
    assert!(screen.contains("audit the store"), "{screen}");
    assert!(
        !screen.contains("other conversation"),
        "another conversation's tree is in a subagent's session list:\n{screen}"
    );
}

/// The one word the daemon's list is authoritative for, in both directions: `state`. A row this
/// head watched keeps every richer field, but a `false` retires a `running` it still claims and a
/// `true` overrides a settled row. `fold_subagents` runs at every `load`, so neither wins twice.
#[test]
fn the_session_list_owns_the_word_running_and_the_event_owns_everything_else() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false)],
        Hub::new("s").snapshot(),
    ));
    let watched = |state: &str, answer: Option<&str>| SessionEvent::Subagent {
        subagent_id: "s-sub-1".into(),
        state: state.into(),
        prompt: "find the bug".into(),
        role: "coder".into(),
        task: "audit the store".into(),
        model: "qwen-3.8-flash-next".into(),
        answer: answer.map(str::to_string),
        slug: String::new(),
    };
    a.apply(ServerFrame::Event(env(
        1,
        watched("done", Some("3529 files")),
    )));
    assert_eq!(a.subagents[0].state, "done");

    // The list says a turn is generating in that child. The word is the list's, and the
    // row's own richer facts survive it - a child asked for more work is a running child.
    let mut live = a_family();
    live[1].status.running = true;
    a.apply(hello("s", live, Hub::new("s").snapshot()));
    assert_eq!(
        a.subagents[0].state, "running",
        "the list's live word lost to a row"
    );
    assert_eq!(a.subagents[0].role, "coder", "the event's row was replaced");
    assert_eq!(a.subagents[0].task, "audit the store");
    assert_eq!(a.subagents[0].answer.as_deref(), Some("3529 files"));

    // And the other way round: the child has stopped, and the row still claims it is
    // running. The finish happened before the list was cut, so the list is the later
    // word - and the count above the composer stops lying about a child that is idle.
    let mut stopped = a_family();
    stopped[1].status.running = false;
    a.apply(hello("s", stopped, Hub::new("s").snapshot()));
    assert_eq!(
        a.subagents[0].state, "",
        "a stale `running` outlived the list that denied it"
    );
    assert!(
        !a.screen(100, 24).join("\n").contains("subagent running"),
        "a child that is not generating is counted as running"
    );
    // What the list cannot speak to is kept as the event said it: the answer was `done`.
    assert_eq!(a.subagents[0].answer.as_deref(), Some("3529 files"));
}

/// The subagent tree is the parent's fact: a head standing in a child draws neither the parent's
/// running rows nor the row of the session it is looking at, and on the way back the daemon
/// replays the parent's retained events after `Hello`, so the tree is rebuilt from the same events.
#[test]
fn switching_into_a_subagent_drops_the_parents_tree_and_coming_back_rebuilds_it() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        Hub::new("s").snapshot(),
    ));
    let spawn = SessionEvent::Subagent {
        subagent_id: "s-sub-1".into(),
        state: "running".into(),
        prompt: "find the bug".into(),
        role: "coder".into(),
        task: String::new(),
        model: String::new(),
        answer: None,
        slug: String::new(),
    };
    a.apply(ServerFrame::Event(env(1, spawn.clone())));
    a.key(Key::CtrlG);
    // Enter is the way in.
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-1".into())));
    assert!(!a.is_open(Surface::Subagents), "switching closes the pane");

    a.apply(hello(
        "s-sub-1",
        vec![brief("s", "parent", true)],
        Hub::new("s-sub-1").snapshot(),
    ));
    assert_eq!(a.session_id, "s-sub-1");
    assert!(a.subagents.is_empty(), "the parent's tree came along");
    let screen = a.screen(100, 24).join("\n");
    assert!(!screen.contains("subagent running"), "{screen}");

    // Back to the parent: Hello, then the replayed backlog.
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(1, spawn)));
    assert_eq!(a.subagents.len(), 1);
    a.key(Key::CtrlG);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("find the bug"), "{screen}");
}

/// A child still copying its workspace or booting its VM is listed as `opening`. The read doors wait
/// on it - nothing to read, no session to pick a model for. Enter is not a read door either: it opens
/// the child's page, since the daemon has no session of its own to ask the store for.
#[test]
fn an_opening_subagent_is_listed_and_enter_opens_its_page() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "opening".into(),
            prompt: "find the bug".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("not attachable yet"), "{screen}");
    assert_eq!(
        a.key(Key::Char('p')),
        None,
        "`p` read a session that is not open"
    );
    let notice = a.notice.clone().unwrap_or_default();
    assert!(
        notice.contains("still opening") && notice.contains("nothing to read yet"),
        "the read door did not say what stops it: {notice:?}"
    );
    assert_eq!(
        a.key(Key::Char('M')),
        None,
        "`M` offered a model card for a session that is not open"
    );
    assert!(
        a.model_card_for.is_none(),
        "an ask was held for a child with no session to seat"
    );
    assert!(
        a.is_open(Surface::Subagents),
        "the pane stays where the operator was"
    );
    assert!(a.sub_out_pending.is_none(), "nothing was asked for");

    // Enter is the page: a trip the store door refuses by name leaves a half-empty pane, so the head
    // shows what it holds of the child instead, and closes the pane the way a switch closes it.
    assert_eq!(
        a.key(Key::Enter),
        None,
        "Enter asked the daemon for a session an opening child does not have: {:?}",
        a.queued
    );
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "no page for the child: {:?}",
        a.notice.clone().unwrap_or_default()
    );
    assert!(
        !a.is_open(Surface::Subagents),
        "entering an opening child left the pane open behind the page"
    );
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("still opening"),
        "the page does not say where the child is:\n{screen}"
    );
}

/// Enter on a subagent row IS the switch into that subagent's session, which is where the rest of
/// this head puts the moving act; the read that leaves the head where it was has its own key (`p`).
#[test]
fn enter_on_a_subagent_row_switches_into_its_session() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Switch("s-sub-1".into())),
        "Enter read the row instead of going to it"
    );
    assert!(!a.is_open(Surface::Subagents), "switching closes the pane");
    assert!(
        a.sub_out_pending.is_none(),
        "Enter asked for the output; that is `p`'s job now"
    );
}

/// The READ stays reachable, on a key that is neither Enter nor Esc - `p`. It is not a lesser act:
/// it is what `ClientFrame::Peek` exists for, a child's output read without moving the head, and
/// the ask is remembered so a rejection has something to end.
#[test]
fn p_reads_a_subagents_output_without_moving_the_head() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    assert_eq!(a.key(Key::Char('p')), Some(Action::Peek("s-sub-1".into())));
    assert_eq!(a.sub_out_pending.as_deref(), Some("s-sub-1"));
    assert!(
        a.is_open(Surface::Subagents),
        "the tree stays open under the read"
    );
    assert!(a.session_id.is_empty(), "reading moved the head");
}

#[test]
fn a_peeked_subagent_shows_its_tool_output_and_spills_the_whole_view() {
    let mut a = app();
    a.sub_out_pending = Some("s-sub-1".into());
    a.apply(ServerFrame::Peeked {
        session_id: "s-sub-1".into(),
        dropped: 3,
        snapshot: None,
        events: vec![
            env(
                1,
                SessionEvent::TranscriptContent {
                    item_id: "i1".into(),
                    item: Box::new(TranscriptItem::ToolResult {
                        call_id: "c1".into(),
                        name: "bash".into(),
                        outcome: letibot_transcript::ToolOutcome::Ok,
                        payload: "line one\nline two".into(),
                        edits: Vec::new(),
                        origin: None,
                        media: None,
                        ran_ms: None,
                        decision: None,
                        blobs: Vec::new(),
                    }),
                },
            ),
            env(
                2,
                SessionEvent::ToolFinished {
                    turn_id: "t1".into(),
                    call_id: "c1".into(),
                    outcome: letibot_transcript::ToolOutcome::Ok,
                    payload_digest: "d".into(),
                    inline_bytes: 18,
                    full_bytes: 400,
                    spill: Some("/spill/c1".into()),
                    repairs: 0,
                    edits: Vec::new(),
                },
            ),
        ],
    });
    // The ask is answered; the view is the tool results, verbatim, with the
    // spill locator named and the drop disclosed.
    assert!(a.sub_out_pending.is_none());
    let v = a.sub_out.as_ref().expect("the view opened");
    assert_eq!(v.session_id, "s-sub-1");
    assert_eq!(v.dropped, 3);
    // No snapshot, so this is the FALLBACK and it says so: the daemon answered with its event
    // ring because that is all it had, and a reader who could not tell this from a session drawn
    // from its rows would be reading a different thing than they think.
    assert!(v.degraded, "an event-ring answer is the fallback");
    let text = v.lines.join("\n");
    assert!(text.contains("· bash — ok"), "{text}");
    assert!(text.contains("line one"), "{text}");
    assert!(text.contains("line two"), "{text}");
    assert!(text.contains("/spill/c1"), "{text}");
    // The whole view is on disk, at a name a re-read overwrites, under the head's own runtime dir
    // and never a world-readable /tmp. The writer is exercised under a directory this test owns.
    let spill = v.spill.as_ref().expect("spilled");
    assert!(
        spill.ends_with("/letibot/subagent-s-sub-1.log") || spill.contains("/letibot-"),
        "{spill}"
    );
    assert!(
        !spill.starts_with("/tmp/letibot-subagent"),
        "spilled to a predictable /tmp name: {spill}"
    );
    let _ = std::fs::remove_file(spill);
    let dir = std::env::temp_dir().join(format!("letibot-peek-test-{}", std::process::id()));
    let under = spill_sub_out_under(&dir, "s-sub-1", &v.lines).expect("spilled");
    assert!(under.starts_with(dir.to_str().unwrap()), "{under}");
    let on_disk = std::fs::read_to_string(&under).expect("read");
    assert!(on_disk.contains("line two"), "{on_disk}");
    let _ = std::fs::remove_dir_all(&dir);
    // And the pane draws, header and disclosure included.
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("subagent output"), "{screen}");
    assert!(screen.contains("3 earlier events"), "{screen}");
    // And the degraded sentence reaches the screen, naming the way to the real draw.
    assert!(screen.contains("event ring"), "{screen}");
}

#[test]
fn esc_leaves_the_output_and_enter_switches_into_the_subagent() {
    let mut a = app();
    // `running`, not `done` - a finished child is under the folded `finished` group and is
    // not a stop, and this test is about the keys acting on a child that is one.
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    // `p` opens the read - the key that is neither Enter nor Esc.
    a.key(Key::Char('p'));
    a.apply(ServerFrame::Peeked {
        session_id: "s-sub-1".into(),
        dropped: 0,
        snapshot: None,
        events: vec![],
    });
    // An empty scrollback says so; it does not look like a missing session.
    // "Neither an answer nor tool output", because a subagent whose whole
    // product is prose has no tool output by design and that is not a fault.
    let v = a.sub_out.as_ref().expect("the view opened");
    assert!(
        v.lines[0].contains("neither an answer nor tool output"),
        "{}",
        v.lines[0]
    );
    // Esc goes back to the tree - the tree, not everything closed. The payload's seam
    // prints `esc closes`, so Esc must mean that while it is up, and this pins that the
    // descent arm added below the panes did not take it.
    a.key(Key::Esc);
    assert!(a.sub_out.is_none());
    assert!(a.is_open(Surface::Subagents), "back to the tree");
    // Enter is the way in.
    assert!(matches!(
        a.key(Key::Enter),
        Some(Action::Switch(id)) if id == "s-sub-1"
    ));
}

#[test]
fn a_running_subagent_row_becomes_done_rather_than_a_second_line() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "done".into(),
            prompt: "Here is the summary.".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    assert_eq!(a.subagents.len(), 1, "done replaces running, not appends");
    assert_eq!(a.subagents[0].state, "done");
    a.key(Key::CtrlG);
    // A `done` child is finished, so it is under the folded group: the pane says how many
    // before it says which, and Enter on that row is what shows them.
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("finished (1)"), "{screen}");
    a.key(Key::Enter);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("done"), "{screen}");
    assert!(screen.contains("Here is the summary."), "{screen}");
}

/// The pane's row is the TASK and the child's answer is the subtitle beside it: `prompt` held a
/// title on the opening states and the answer's first line on the finish, and a field whose
/// meaning depends on `state` cannot be read as the row. So the event carries both, separate.
#[test]
fn a_subagent_row_shows_the_task_and_the_answer_beside_it() {
    let mut a = app();
    a.key(Key::CtrlG);
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "done".into(),
            // The LEGACY meaning on the finish: the answer's first line. Kept, so an old
            // head is unchanged.
            prompt: "twelve rows have no reader".into(),
            role: "coder".into(),
            task: "audit the session store\nand say which rows are never read".into(),
            model: String::new(),
            answer: Some("twelve rows have no reader".into()),
            slug: String::new(),
        },
    )));
    // Unfold the `finished` group, where a `done` child lives; the cursor starts on the
    // group row because it is the only stop.
    a.key(Key::Enter);
    let frame = a.screen(120, 40);
    let screen = frame.join("\n");
    // The whole task, flattened to the row - both of its lines are there, and *both*
    // words of it, which is the difference from the legacy field's first line alone.
    assert!(
        screen.contains("audit the session store and say which rows are never read"),
        "{screen}"
    );
    // And the answer is its own clause, the subtitle, not the row.
    assert!(screen.contains("twelve rows have no reader"), "{screen}");
    let row = frame
        .iter()
        .find(|l| l.contains("audit the session store"))
        .expect("the task's row");
    assert!(
        !row.contains("twelve rows have no reader"),
        "the answer was drawn AS the task — the field-that-means-two-things defect is \
             back: {row}"
    );
}

/// Stopping the daemon stops the work, and the card says so: a running job is an hour of `cargo
/// test`, a running subagent is a session mid-task, both die with the daemon - and the stop row
/// named only the cold prefill, the cost that reverses itself, while omitting the one that does not.
#[test]
fn the_stop_row_names_the_jobs_and_subagents_that_die_with_the_daemon() {
    let mut a = app();
    a.clock(1_000);
    a.session_id = "s".into();
    // A running job and a running subagent, beside a settled one of each: only
    // the RUNNING count is the warning's, and settled work must not inflate it.
    a.apply(jobs_frame(
        "s",
        vec![
            daemon_job("j1", "cargo test --release", true),
            daemon_job("j2", "wc -l notes", false),
        ],
    ));
    a.subagents = vec![
        SubagentState {
            session_id: "s-sub-1".into(),
            state: "running".into(),
            generating: true,
            prompt: "audit the store".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            spawned_ms: 0,
            slug: String::new(),
        },
        SubagentState {
            session_id: "s-sub-2".into(),
            state: "done".into(),
            generating: false,
            prompt: "finished".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            spawned_ms: 0,
            slug: String::new(),
        },
    ];
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    assert!(a.quit_card, "two presses open the card");
    let card = a.quit_choices();
    assert!(
        card[1]
            .1
            .contains("1 job and 1 subagent are running and stop with the daemon"),
        "the running pair is named on the stop row:\n{:?}",
        card[1].1
    );
    // And drawn: the card is where the operator reads it, and a warning that
    // wraps off the glass is a warning nobody saw.
    let screen = a.screen(110, 30).join("\n");
    assert!(
        screen.contains("stop with the daemon"),
        "the warning reached the glass:\n{screen}"
    );
    // And the cheap row is unchanged by any of it - leaving the head stops
    // nothing, and a card that blurred that would be the defect this one exists
    // to prevent.
    assert!(
        !card[0].1.contains("stop with the daemon"),
        "the cheap row names no dying work: {:?}",
        card[0].1
    );
}

/// The quit card says what else a stop kills: another session's running turn, a reviewer
/// mid-verdict and a gate on a target. The card's own counts are this session's jobs and subagents,
/// so on a daemon with four busy sessions the cheap row and the killing row read alike.
#[test]
fn the_quit_card_says_which_other_work_a_stop_kills() {
    let mut a = app();
    a.apply(ServerFrame::Sessions {
        sessions: vec![
            brief("s-1", "the other one", true),
            brief("s-2", "quiet", false),
        ],
        current: "s-1".into(),
        created: None,
        archived: Vec::new(),
    });
    a.apply(queue_frame(queues(
        vec![queue_review_row("r-1", "reviewing")],
        vec![queue_merge_row("m-1", "gating")],
    )));
    a.key(Key::CtrlC);
    a.key(Key::CtrlC);
    assert!(a.quit_card, "two presses open the card");
    // The rows, with the card's own indent folded out of the comparison: the sentence wraps at the
    // card's width, and what it says is the assertion.
    let said = said_on_the_card(&a);
    assert!(
        said.contains(
            "stopping also kills 1 other session's turn, the reviewer's judgement and the gate \
             on `main`."
        ),
        "the card names the work that dies outside this session:\n{said}"
    );

    // And a daemon with nothing else running says nothing about it.
    let mut quiet = app();
    quiet.key(Key::CtrlC);
    quiet.key(Key::CtrlC);
    let said = said_on_the_card(&quiet);
    assert!(!said.contains("stopping also kills"), "{said}");
}

/// The quit card's rows as one sentence: whitespace folded, so a row the card wrapped reads the same
/// as one it did not.
fn said_on_the_card(a: &App) -> String {
    a.quit_card_lines(120)
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_running_subagent_is_counted_on_the_top_border_and_a_done_one_is_not() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    let screen = a.screen(100, 24);
    let row = screen
        .iter()
        .find(|l| l.contains("subagent"))
        .expect("the count is on the screen");
    assert!(row.contains("1 subagent running"), "{row}");
    assert!(row.contains('╭'), "pinned to the top edge: {row}");
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "done".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    assert!(
        !a.screen(100, 24).join("\n").contains("subagent running"),
        "a fact that exists only while it does"
    );
}

/// A child with a tool call in flight is a working child, and it is counted. The list's
/// `SessionStatus::running` is an instant - a turn generating now - and a child executing a
/// `cargo test` generates nothing, so reading that `false` as finished drops live children.
#[test]
fn a_child_with_a_tool_call_in_flight_is_counted() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));
    // The call is executing, so nothing is generating. The list is cut now, and its word
    // about this instant is the only thing it can say.
    let mut list = a_family();
    list[1].status.running = false;
    a.apply(hello("s", list, Hub::new("s").snapshot()));
    assert_eq!(
        a.subagents[0].state, "running",
        "the list's `false` retired a child that has not finished"
    );
    assert!(
        !a.subagents[0].is_finished(),
        "a child with a call in flight is a live row"
    );
    let row = count_row(&mut a);
    assert!(row.contains("1 subagent running"), "{row}");
    // And the pane says which of the two facts it is - up, with no turn generating this
    // instant, which is exactly what a call in flight looks like from here. The word is the
    // head's, like `state unknown` beside it; the child's own words are the four states.
    a.key(Key::CtrlG);
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("[~]"), "the live mark is gone:\n{screen}");
    assert!(
        screen.contains("waiting"),
        "the pane does not say the child is up and not generating:\n{screen}"
    );
}

/// A child that stopped its turn with an interim message has not finished, and it counts: `answer`
/// rides the `done` and nothing else, so a row with no answer is a child that has not ended, and
/// the count must not flap with the list's instantaneous measurement.
#[test]
fn a_child_that_stopped_its_turn_with_an_interim_message_still_counts() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));
    assert_eq!(
        a.subagents[0].answer, None,
        "an interim line is not an answer, and the daemon says so by publishing no `answer`"
    );
    // The list is cut between the child's turns, so its `running` alternates. The count must
    // read 1 at every one of them.
    for (i, generating) in [false, true, false, false, true].into_iter().enumerate() {
        let mut list = a_family();
        list[1].status.running = generating;
        a.apply(hello("s", list, Hub::new("s").snapshot()));
        let row = count_row(&mut a);
        assert!(
            row.contains("1 subagent running"),
            "frame {i} (generating={generating}) dropped a live child: {row}"
        );
    }
}

/// The footer's number is the rows the pane draws, not a second rule about them: it counted
/// `state == "running"` while the pane's group was built from [`SubagentState::is_finished`], so a
/// child in `opening` was drawn live and left out of the number. Both read one predicate now.
#[test]
fn the_footers_number_is_the_rows_the_pane_draws() {
    let mut a = app();
    // One child of each kind the pane can draw: up and generating, still opening, and ended.
    let mut live = brief("s-sub-1", "the one that is up", true);
    live.parent_session_id = Some("s".into());
    let mut opening = brief("s-sub-2", "the one still opening", false);
    opening.parent_session_id = Some("s".into());
    let mut done = brief("s-sub-3", "the one that finished", false);
    done.parent_session_id = Some("s".into());
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false), live, opening, done],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        child_event("s-sub-2", "opening", None),
    )));
    a.apply(ServerFrame::Event(env(
        3,
        child_event("s-sub-3", "done", Some("3529 files")),
    )));
    assert!(
        !a.subagents_finished_open,
        "the premise: the finished group is folded, so every `Agent` stop is a live row"
    );
    // The pane's own enumeration, read the way the pane and its keys read it.
    let drawn = a
        .subagent_stops()
        .iter()
        .filter(|s| matches!(s, SubStop::Agent(_)))
        .count();
    assert_eq!(drawn, 2, "the two live children are the pane's active rows");
    let row = count_row(&mut a);
    assert!(row.contains("2 subagents running"), "{row}");
    // And the same number, counted off the marks the pane drew. The two live rows wear a
    // mark - `[~]` for `running`, `[…]` for `opening` - and the finished one is under the fold.
    a.key(Key::CtrlG);
    let screen = a.screen(100, 24).join("\n");
    let marks = screen
        .lines()
        .filter(|l| l.contains("[~]") || l.contains("[\u{2026}]"))
        .count();
    assert_eq!(
        marks, drawn,
        "the drawn live marks and the pane's stops disagree:\n{screen}"
    );
    assert_eq!(
        drawn, 2,
        "and the footer said `2 subagents running` for exactly these:\n{screen}"
    );
}

/// The merge queue's gatekeeper is not one of this session's subagents: the daemon runs the
/// reviewer as a child of this session so its approvals reach this head, but nobody here started
/// it, so it stays out of the pane and the count.
#[test]
fn a_gatekeeper_child_is_not_counted_or_listed() {
    let mut a = app();
    a.apply(hello("s", Vec::new(), Hub::new("s").snapshot()));
    // A normal child and the reviewer, both live.
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-gk".into(),
            state: "running".into(),
            prompt: letibot_sessionlog::GATEKEEPER_TITLE_PREFIX.into(),
            role: "gatekeeper".into(),
            task: format!(
                "{} judge the branch",
                letibot_sessionlog::GATEKEEPER_TITLE_PREFIX
            ),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, vec!["s-sub-1"], "the reviewer is in the tree: {ids:?}");
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("1 subagent running"), "{screen}");

    // And rebuilt from the session list, where only the title can say what it is.
    let mut gk = brief(
        "s-sub-gk",
        &format!(
            "{} A subagent has finished work",
            letibot_sessionlog::GATEKEEPER_TITLE_PREFIX
        ),
        true,
    );
    gk.parent_session_id = Some("s".into());
    let mut child = brief("s-sub-1", "find the bug", true);
    child.parent_session_id = Some("s".into());
    a.apply(ServerFrame::Sessions {
        sessions: vec![brief("s", "parent", false), child, gk],
        current: "s".into(),
        created: None,
        archived: Vec::new(),
    });
    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["s-sub-1"],
        "rebuilt with the reviewer in it: {ids:?}"
    );
}

/// The finished fold survives the round trip down into a child and back up: `fold_subagents` must
/// not write `subagents_finished_open` to land its cursor, or a folded group of two hundred
/// children comes back open. The cursor lands on the `finished` group row instead.
#[test]
fn the_fold_survives_going_down_into_a_child_and_back_up() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    // The premise: `s-sub-1` is running and `s-sub-2` is not, so the pane has one live row and
    // a folded group of one.
    assert!(
        !a.subagents_finished_open,
        "the premise: the finished group starts folded"
    );
    a.key(Key::CtrlG);

    // Down: Enter on the live child is the switch, and the child's own session has no children
    // of its own.
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-1".into())));
    a.apply(hello("s-sub-1", a_family(), Hub::new("s-sub-1").snapshot()));
    assert_eq!(a.session_id, "s-sub-1");

    // The child ENDS while the operator is inside it - the event, and the list that no
    // longer measures a turn generating in it. This is the whole of the reproduction.
    a.apply(ServerFrame::Event(env(
        5,
        child_event("s-sub-1", "done", Some("the answer")),
    )));
    let mut ended = a_family();
    ended[1].status.running = false;

    // Up: one Esc, then the parent's `Hello` - which carries the list `fold_subagents` reads.
    assert_eq!(a.key(Key::Esc), Some(Action::Switch("s".into())));
    a.apply(hello("s", ended, Hub::new("s").snapshot()));

    assert!(
        !a.subagents_finished_open,
        "the round trip re-opened the group the operator had folded"
    );
    // And it is drawn folded: the finished children are under the group row and not on the
    // glass, read off the screen rather than off the flag.
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("finished (2)"), "{screen}");
    assert!(
        !screen.contains("find the bug in the reader"),
        "the child the operator left is drawn, so the group is open:\n{screen}"
    );
    assert!(!screen.contains("audit the store"), "{screen}");
}

/// A child ending does not re-open the group the operator folded: the fold is the operator's, and a
/// row landing under it is not a reason to open it - whether the re-open would arrive with the
/// round trip or with a later list frame.
#[test]
fn a_child_ending_does_not_re_open_the_fold() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));
    a.key(Key::CtrlG);

    // Fold the group the way the operator folds it: Enter on the group row. The cursor starts
    // on the live child, so one Down lands on the group.
    a.key(Key::Down);
    assert_eq!(
        a.subagent_stops().get(a.subagents_sel),
        Some(&SubStop::Finished),
        "the cursor is not on the group row"
    );
    a.key(Key::Enter);
    assert!(
        a.subagents_finished_open,
        "Enter on the group row unfolds it"
    );
    a.key(Key::Enter);
    assert!(!a.subagents_finished_open, "and Enter folds it again");

    // The live child ends: the event, and a list that no longer measures a turn in it.
    a.apply(ServerFrame::Event(env(
        2,
        child_event("s-sub-1", "done", Some("the answer")),
    )));
    let mut ended = a_family();
    ended[1].status.running = false;
    a.apply(ServerFrame::Sessions {
        sessions: ended,
        current: "s".into(),
        created: None,
        archived: Vec::new(),
    });

    assert!(
        !a.subagents_finished_open,
        "a child ending re-opened the group the operator folded"
    );
    let screen = a.screen(100, 24).join("\n");
    assert!(screen.contains("finished (2)"), "{screen}");
    assert!(
        !screen.contains("find the bug in the reader"),
        "the ended child is drawn, so the group is open:\n{screen}"
    );
}

/// A subagent's two lines are one entry: the pointer over its facts lights both, and a click
/// there selects it - the same block, under the pointer and under the click.
#[test]
fn a_two_line_entry_is_one_block_under_the_pointer_and_the_click() {
    let mut a = app();
    let mut fam = vec![brief("s", "parent", false)];
    for (id, title) in [("s-sub-a", "first task"), ("s-sub-b", "second task")] {
        let mut b = brief(id, title, true);
        b.parent_session_id = Some("s".into());
        fam.push(b);
    }
    a.apply(hello("s", fam, Hub::new("s").snapshot()));
    a.key(Key::CtrlG);
    let screen = a.screen(120, 30);
    let task = screen
        .iter()
        .position(|l| l.contains("second task"))
        .expect("the second entry");
    let facts = task + 1;
    assert!(
        !screen[facts].trim().is_empty(),
        "the premise: a facts line under it"
    );
    a.key(Key::Hover {
        x: 8,
        y: facts as u16,
    });
    let lit = a.screen(120, 30);
    assert!(
        lit[task].contains("\x1b[22m"),
        "the task line is not lit: {:?}",
        lit[task]
    );
    assert!(lit[facts].contains("\x1b[22m"), "the facts line is not lit");
    let before = a.subagents_sel;
    a.key(Key::Click {
        x: 8,
        y: facts as u16,
    });
    assert_ne!(
        a.subagents_sel, before,
        "a click on the facts line selected nothing"
    );
    let picked = a.screen(120, 30);
    assert!(
        picked[task].contains('▸'),
        "the second entry is not the selected one: {:?}",
        picked[task]
    );
}

// ─────────────────── the wait a switch is, and what is drawn for it ───────────────────

/// Entering a subagent is a round trip, and the head says so while it happens: both arms of
/// `App::switch_to` share one state (`fetching` + `attaching`), so before the `Hello` the status
/// row names where the head is going and the conversation it still draws is not passed off as that.
#[test]
fn entering_a_subagent_says_that_a_switch_is_in_flight() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.key(Key::CtrlG);
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-1".into())));

    // The wait, which is the whole finding. Nothing has answered yet.
    assert!(
        a.attaching,
        "the head asked for a session and draws as though it had arrived"
    );
    let screen = a.screen(120, 30).join("\n");
    assert!(
        screen.contains("switching to find the bug in the reader"),
        "the status row says nothing about the switch:\n{screen}"
    );
    // The cat too - the same placeholder a first attach draws, from the same field: *the head
    // has been told nothing yet*. A spinner is the honest answer here and a banner is not.
    assert!(
        screen.contains("asking the daemon"),
        "the conversation does not show the wait:\n{screen}"
    );

    // The daemon answers with the second `Hello`, and the state ends with it.
    a.apply(hello("s-sub-1", a_family(), Hub::new("s-sub-1").snapshot()));
    assert!(!a.attaching, "the Hello did not end the wait");
    assert_eq!(a.session_id, "s-sub-1");
    let screen = a.screen(120, 30).join("\n");
    assert!(
        !screen.contains("switching to"),
        "the sentence outlived the switch:\n{screen}"
    );
}

/// A `Hello` for some OTHER session does not end the wait for the one asked for, which is why
/// `fetching` is a session id rather than a flag: the daemon may seat the head somewhere first, and
/// a pending state cleared on the wrong `Hello` would take the sentence down mid-move.
#[test]
fn a_hello_for_another_session_leaves_the_switch_pending() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.key(Key::CtrlG);
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-1".into())));
    // The answer to something else entirely - the daemon seating this head where it already was.
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    assert!(
        a.attaching,
        "a Hello for the session being LEFT ended the wait"
    );
    let screen = a.screen(120, 30).join("\n");
    assert!(screen.contains("switching to"), "{screen}");
}

/// `esc` out of a subagent draws the list it came out of, not the child's empty one: the pane lists
/// the CURRENT session's children, so for as long as the switch took it drew `none spawned yet`
/// over a parent with two of them. `fetching` names the session the list belongs to.
#[test]
fn esc_out_of_a_subagent_lists_the_parent_before_the_switch_lands() {
    let mut a = inside_a_subagent();
    assert!(
        a.subagents.is_empty(),
        "the premise: the child has no children"
    );
    assert_eq!(a.key(Key::Esc), Some(Action::Switch("s".into())));
    assert!(a.is_open(Surface::Subagents));

    // Before the parent's `Hello` - the state the operator sat in.
    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["s-sub-1", "s-sub-2"],
        "the pane drew the child's children while going up to the parent: {ids:?}"
    );
    let screen = a.screen(100, 24).join("\n");
    assert!(
        !screen.contains("none spawned yet"),
        "the pane claims nothing was spawned, over the list it came out of:\n{screen}"
    );
    assert!(screen.contains("find the bug in the reader"), "{screen}");
    // And the cursor is on the row the operator climbed out of, which is the row the pane was
    // opened FOR - `up_from`, read once the list it names is the one on the screen.
    assert_eq!(
        a.subagents[a.subagents_sel].session_id, "s-sub-1",
        "the cursor is not on the child this head came out of"
    );
    // The move is still in flight, and the screen says that too.
    assert!(a.attaching);
    assert!(screen.contains("switching to"), "{screen}");

    // The parent's `Hello` rebuilds the same list - one answer, not two.
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    assert_eq!(a.session_id, "s");
    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, vec!["s-sub-1", "s-sub-2"], "{ids:?}");
    assert_eq!(a.subagents[a.subagents_sel].session_id, "s-sub-1");
}

/// A parent with two LIVE children, so the second row is a child and not the folded group: the row
/// a head climbs out of has to be one the pane can put the cursor on.
fn two_live_children() -> Vec<SessionBrief> {
    let mut one = brief("s-sub-1", "find the bug in the reader", true);
    one.parent_session_id = Some("s".into());
    let mut two = brief("s-sub-2", "audit the store", true);
    two.parent_session_id = Some("s".into());
    vec![brief("s", "parent", false), one, two]
}

/// Esc up lands on the child the head came out of, and the snapshot that answers the switch does
/// not take that away: the operator's cursor went to the top row instead of the child's.
#[test]
fn a_snapshot_after_esc_up_keeps_the_cursor_on_the_child_it_came_from() {
    let mut a = app();
    a.apply(hello("s", two_live_children(), Hub::new("s").snapshot()));
    a.key(Key::CtrlG);
    // Down onto the second child, so the row this head goes into is not the pane's first.
    a.key(Key::Down);
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-2".into())));
    a.apply(hello(
        "s-sub-2",
        two_live_children(),
        Hub::new("s-sub-2").snapshot(),
    ));

    assert_eq!(a.key(Key::Esc), Some(Action::Switch("s".into())));
    assert_eq!(
        a.subagents[a.subagents_sel].session_id, "s-sub-2",
        "the pane did not open on the child this head came out of"
    );

    // The parent's answer lands after the Esc, which is the order real use has.
    a.apply(hello("s", two_live_children(), Hub::new("s").snapshot()));
    assert_eq!(a.session_id, "s");
    assert_eq!(
        a.subagents[a.subagents_sel].session_id, "s-sub-2",
        "the snapshot after the esc moved the cursor to the first row"
    );
}

/// A child that is gone from the list by the time the snapshot lands is clamped, not sent to the
/// top: the cursor keeps the place it had, cut to the rows that are there.
#[test]
fn a_child_gone_from_the_list_clamps_the_cursor_rather_than_the_top_row() {
    let mut a = app();
    let mut family = two_live_children();
    let mut three = brief("s-sub-3", "count the rows the store never reads", true);
    three.parent_session_id = Some("s".into());
    family.push(three);
    a.apply(hello("s", family.clone(), Hub::new("s").snapshot()));
    a.key(Key::CtrlG);
    a.key(Key::Down);
    a.key(Key::Down);
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-3".into())));
    a.apply(hello("s-sub-3", family, Hub::new("s-sub-3").snapshot()));

    assert_eq!(a.key(Key::Esc), Some(Action::Switch("s".into())));
    // The parent answers without the child this head came out of.
    a.apply(hello("s", two_live_children(), Hub::new("s").snapshot()));
    let ids: Vec<&str> = a.subagents.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, vec!["s-sub-1", "s-sub-2"], "{ids:?}");
    assert_eq!(
        a.subagents_sel, 1,
        "the cursor was sent to the top row instead of being clamped to the rows that are there"
    );
}

/// Entering a subagent stops drawing the conversation it is LEAVING: `body_window` pushed the
/// attach cat after every row of the session being left, so the pane showed the parent's
/// conversation with a spinner squeezed under it.
#[test]
fn entering_a_subagent_stops_drawing_the_conversation_it_is_leaving() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    shell_row(&mut a, 1, "s.0", "user", operator_row("PARENT-QUESTION"));
    shell_row(
        &mut a,
        3,
        "s.1",
        "assistant",
        TranscriptItem::Assistant {
            text: "PARENT-ANSWER".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    // The premise: the parent's conversation is what the pane is drawing.
    let before = a.screen(100, 24).join("\n");
    assert!(
        before.contains("PARENT-QUESTION") && before.contains("PARENT-ANSWER"),
        "the premise: the parent's conversation is on the screen\n{before}"
    );

    a.key(Key::CtrlG);
    assert_eq!(a.key(Key::Enter), Some(Action::Switch("s-sub-1".into())));

    // Nothing has answered yet. The pane is the one the operator reported: a full screen
    // of the session he asked to leave.
    let during = a.screen(100, 24).join("\n");
    assert!(
        !during.contains("PARENT-ANSWER"),
        "the conversation pane still draws the session being left:\n{during}"
    );
    assert!(
        !during.contains("PARENT-QUESTION"),
        "the conversation pane still draws the session being left:\n{during}"
    );
    // And what it draws instead says what is happening, in the place he is looking.
    assert!(
        during.contains("asking the daemon"),
        "the pane shows neither the wait nor the conversation:\n{during}"
    );
    assert!(
        during.contains("leaving parent for find the bug in the reader"),
        "the pane does not say which session it left or which it is waiting for:\n{during}"
    );
    assert!(
        during.contains("switching to find the bug in the reader"),
        "nothing on the screen says where this head is going:\n{during}"
    );

    // The child's `Hello`: its conversation, and nothing of the parent's.
    a.apply(hello("s-sub-1", a_family(), Hub::new("s-sub-1").snapshot()));
    shell_row(
        &mut a,
        1,
        "s-sub-1.0",
        "user",
        operator_row("CHILD-QUESTION"),
    );
    let after = a.screen(100, 24).join("\n");
    assert!(!a.attaching, "the Hello did not end the wait");
    assert!(after.contains("CHILD-QUESTION"), "{after}");
    assert!(!after.contains("PARENT-ANSWER"), "{after}");
    assert!(
        !after.contains("leaving parent"),
        "the sentence outlived the switch it describes:\n{after}"
    );
}

/// The resume arm is the same rule - a session the daemon does not hold is fetched from the
/// store, which is the slower wait of the two, and the conversation being left must not be
/// passed off as the one asked for while it happens.
#[test]
fn resuming_a_stored_session_also_stops_drawing_the_one_being_left() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        TranscriptItem::Assistant {
            text: "PARENT-ANSWER".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    let mut stored = brief("s-stored", "a conversation on disk", false);
    stored.live = false;
    a.sessions.push(stored);
    assert_eq!(
        a.switch_to("s-stored".into()),
        Some(Action::ResumeSession("s-stored".into()))
    );
    let during = a.screen(100, 24).join("\n");
    assert!(
        !during.contains("PARENT-ANSWER"),
        "the pane draws the session being left while the store is read:\n{during}"
    );
    assert!(
        during.contains("leaving parent for a conversation on disk"),
        "{during}"
    );
    assert!(
        during.contains("switching to a conversation on disk"),
        "{during}"
    );
}

/// The live card a review-queue reviewer raised, relayed to the main session: `adj-…-0039` as it
/// reached rano's head, with the daemon's role and short workspace on it.
fn relayed_reviewer_card() -> OpenDecision {
    use letibot_sessionlog::event::{OptionKind, SubagentAsk};
    let mut d = decision_with(&[
        OptionKind::AllowOnce,
        OptionKind::AllowSession,
        OptionKind::RejectOnce,
        OptionKind::RejectAlways,
    ]);
    d.req_id = "adj-s-gatekeeper-c74d1fd17483-sub-1794780037103219957-0039".into();
    d.summary = "`bash` wants exec access to `clippy-driver --version`".into();
    d.target = "clippy-driver --version".into();
    d.access = "exec".into();
    d.detail = "ask — intents [unknown] over []".into();
    d.because = "workspace: review clone of agent-p2-followups".into();
    d.options_note =
        "no always-allow here: a rule from a queue session's ask would cover the whole box".into();
    d.subagent = Some(SubagentAsk {
        handle: "s-gatekeeper-c74d1fd17483-sub-1794780037103219957".into(),
        task: "You are the gatekeeper. A subagent has finished work on a branch, and you judge \
               whether it may land."
            .into(),
        root: "s-main".into(),
        role: "reviewer of agent-p2-followups (rano review queue)".into(),
    });
    d
}

/// A relayed reviewer's card names the asker by role and work, not by its id and brief, and drops
/// the lines that only a debugger reads.
#[test]
fn a_relayed_reviewer_card_names_the_reviewer_and_drops_the_debug_lines() {
    let mut a = app();
    a.apply(mode_settings("allow-all", MODES));
    let drawn = a.decision_lines(&relayed_reviewer_card(), 160).join("\n");

    assert!(
        drawn.contains("from the reviewer of agent-p2-followups (rano review queue)"),
        "{drawn}"
    );
    assert!(!drawn.contains("s-gatekeeper-c74d1fd17483-sub"), "{drawn}");
    assert!(!drawn.contains("You are the gatekeeper"), "{drawn}");
    assert!(!drawn.contains("a subagent's call"), "{drawn}");
    // The asker sits under the question, above the command.
    let who = drawn.find("from the reviewer").unwrap();
    assert!(drawn.find("? ").unwrap() < who, "{drawn}");
    assert!(
        who < drawn.find("clippy-driver --version").unwrap(),
        "{drawn}"
    );

    assert!(!drawn.contains("intents [unknown]"), "{drawn}");
    assert!(!drawn.contains("the access is what asks"), "{drawn}");
    assert!(!drawn.contains("no oracle was consulted"), "{drawn}");
    assert!(
        drawn.contains("because: workspace: review clone of agent-p2-followups"),
        "{drawn}"
    );
    assert!(!drawn.contains("/tmp/letibot-review-clones"), "{drawn}");

    // The grant is the reviewer's, and this session's mode is not the reviewer's.
    assert!(
        drawn.contains("a session grant covers the asking session only, not this one"),
        "{drawn}"
    );
    assert!(!drawn.contains("until the daemon stops"), "{drawn}");
    assert!(!drawn.contains("mode `allow-all`"), "{drawn}");
    assert!(!drawn.contains("permission.json"), "{drawn}");
    assert!(drawn.contains("no always-allow here"), "{drawn}");
}

/// A reading that found something keeps its line and the clause that explains it, and a mode that
/// has a model decide keeps the oracle line.
#[test]
fn a_known_reading_and_an_oracle_mode_keep_their_lines() {
    use letibot_sessionlog::event::OptionKind;
    let mut a = app();
    a.apply(mode_settings("automode", MODES));
    let mut d = decision_with(&[OptionKind::AllowOnce, OptionKind::RejectOnce]);
    d.access = "exec".into();
    d.detail = "ask — intents [process_control] over [host_other]".into();
    let drawn = a.decision_lines(&d, 160).join("\n");
    assert!(drawn.contains("intents [process_control]"), "{drawn}");
    assert!(drawn.contains("the access is what asks"), "{drawn}");
    assert!(drawn.contains("no oracle was consulted"), "{drawn}");

    // Under `allow-all` no model decides, so the oracle line says nothing.
    a.apply(mode_settings("allow-all", MODES));
    let drawn = a.decision_lines(&d, 160).join("\n");
    assert!(!drawn.contains("no oracle was consulted"), "{drawn}");
}

/// The waiting line under the card does not repeat the card: its ask, and the delivery behind it,
/// are left off while the card is up, and come back when it is put away.
#[test]
fn the_waiting_line_does_not_repeat_the_card_on_screen() {
    use letibot_sessionlog::activity::{Activity, Waiting};
    let mut a = app();
    let d = relayed_reviewer_card();
    let id = d.req_id.clone();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::ActivityChanged {
            activity: Activity::of(vec![Waiting::Delivery, Waiting::Ask(id.clone())]),
        },
    )));
    assert!(a.turn_status(200).contains(&format!("ask {id}")));

    a.open.push(d);
    let line = a.turn_status(200);
    assert!(!line.contains("waiting on"), "{line:?}");

    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::ActivityChanged {
            activity: Activity::of(vec![
                Waiting::Delivery,
                Waiting::Job("j1".into()),
                Waiting::Ask(id.clone()),
            ]),
        },
    )));
    let line = a.turn_status(200);
    assert!(line.contains("job j1"), "{line:?}");
    assert!(!line.contains("ask"), "{line:?}");
    assert!(!line.contains("delivery"), "{line:?}");
}

/// A child that answered and is held for the jobs it started: its row says which job, and it is
/// drawn as live work rather than as one of the finished. The state word is one word and cannot
/// name them, which is what the operator saw - `waiting`, and no job.
#[test]
fn a_held_childs_row_names_the_job_it_is_held_for_and_stays_live() {
    let mut a = app();
    // The daemon's list measures that no turn is generating in the held child: it answered, and
    // what keeps it up is a job of its own, not a round.
    let mut list = a_family();
    list[1].status.running = false;
    a.apply(hello("s", list, Hub::new("s").snapshot()));
    let held = "answered - held for `tests · j41` (`cargo test --release`, 4m12s)";
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "held".into(),
            prompt: held.into(),
            role: "coder".into(),
            task: "port the widgets".into(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));

    // A child that answered and is kept up for its own job is this session's work: the count says
    // so, and the answer it gave is not drawn as one (it has not been given to the parent).
    let row = count_row(&mut a);
    assert!(
        row.contains("1 subagent running"),
        "a held child is neither finished nor idle: {row}"
    );
    assert!(!a.subagents[0].is_finished(), "{:?}", a.subagents[0]);

    // The pane: the job, by handle, by command and by age, under the child's own row.
    a.key(Key::CtrlG);
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("tests · j41"),
        "the child's row does not name the job it is held for:\n{screen}"
    );
    assert!(
        screen.contains("cargo test --release") && screen.contains("4m12s"),
        "the job is named by what it runs and how long it has run:\n{screen}"
    );
    assert!(
        screen.find("port the widgets") < screen.find("finished (1)"),
        "a held child is drawn with the live ones, above the finished group:\n{screen}"
    );

    // The head's clicks read the pane's own record of where each stop was drawn, and the sentence
    // the hold adds is a row of its own: the record moves with the row it names.
    let rows = a.subagents_lines(120);
    let at = a.subagents_stop_rows.clone();
    assert_eq!(at.len(), 2, "a held child, and the finished group: {at:?}");
    assert!(
        rows.get(at[0])
            .is_some_and(|r| r.contains("port the widgets")),
        "the click on row {} is not the held child: {rows:#?}",
        at[0]
    );
    assert!(
        rows.get(at[1]).is_some_and(|r| r.contains("finished (1)")),
        "the finished group's row moved and the click did not: {rows:#?}"
    );
}

/// A child the `[subagents]` cap PARKED: it has a handle and no session yet. Its row says queued -
/// the mark of a queued thing, in the severity table's
/// pending register, and the daemon's own sentence about the cap under it - and it is still live work
/// rather than one of the finished.
#[test]
fn a_queued_child_is_drawn_as_queued_and_not_as_running() {
    let mut a = app();
    // The list measures no turn generating in the child: it never opened a session.
    let mut list = a_family();
    list[1].status.running = false;
    a.apply(hello("s", list, Hub::new("s").snapshot()));
    let said = "queued: the `[subagents]` running cap is full; it starts when a running child \
                finishes";
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "queued".into(),
            prompt: said.into(),
            role: "coder".into(),
            task: "port the widgets".into(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));

    // Live work: not finished, and still spoken of on the composer's edge - as the parked count, which is
    // its own fact and not the running one.
    let i = a
        .subagents
        .iter()
        .position(|s| s.session_id == "s-sub-1")
        .expect("the queued child's row");
    assert!(a.subagents[i].is_queued(), "{:?}", a.subagents[i]);
    assert!(!a.subagents[i].is_finished(), "{:?}", a.subagents[i]);
    let (row, _) = top_edge(&mut a);
    assert!(
        row.contains("1 subagent queued"),
        "a queued child is this session's work, as its own fact: {row:?}"
    );
    assert!(
        !row.contains("running"),
        "a parked child is counted as running: {row:?}"
    );

    // The mark is the pending register's, and it is the queued mark rather than the running one. The
    // palette is on here, because a mark's colour is half of what it says.
    a.cfg.color = true;
    let p = a.cfg.palette();
    let role = crate::ui::severity::role(Some(letibot_sessionlog::pane::Role::Pending));
    let rows = a.subagents_lines(120);
    let at = a.subagents_stop_rows.clone();
    let drawn = at
        .iter()
        .filter_map(|r| rows.get(*r))
        .find(|r| r.contains("port the widgets"))
        .unwrap_or_else(|| panic!("no row for the queued child: {rows:#?}"));
    assert!(
        drawn.contains(&p.paint(role, crate::ui::panes::subagents::QUEUED_MARK)),
        "the queued mark is not drawn in the pending register: {drawn:?}"
    );
    assert!(
        !drawn.contains(&p.paint(role, "[~]")),
        "the queued child still wears the running mark: {drawn:?}"
    );

    // And on the screen: the daemon's sentence under the row, above the finished group, so the pane
    // says what the child waits for instead of leaving `waiting` as the whole story.
    a.key(Key::CtrlG);
    let screen = a.screen(120, 24).join("\n");
    // The cap's own name is drawn as code, so its colour splits the row's words: the sentence is
    // read in the two halves the escape leaves.
    assert!(
        screen.contains("queued: the ") && screen.contains("running cap is full"),
        "the row does not say what the child waits for:\n{screen}"
    );
    assert!(
        screen.find("port the widgets") < screen.find("finished (1)"),
        "a queued child is drawn with the live ones, above the finished group:\n{screen}"
    );
}

/// A queued child has a handle and no session, so `p` reads the brief the spawn carried - the row has
/// no room for it - and `esc` comes back to the pane, not to the conversation. Enter is the child's
/// page, which holds the same brief whole and stays out of the pane.
#[test]
fn p_on_a_queued_child_opens_its_brief_and_esc_comes_back_to_the_pane() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "queued".into(),
            prompt: "queued: the `[subagents]` running cap is full".into(),
            role: "coder".into(),
            task: "port the widgets".into(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    let screen = a.screen(160, 24).join("\n");
    assert!(
        screen.contains("queued, not started") && !screen.contains("waiting"),
        "the queued row does not say it is queued:\n{screen}"
    );

    assert_eq!(
        a.key(Key::Char('p')),
        None,
        "`p` asked for a session that does not exist"
    );
    let whole = super::redcard::popup_text(&mut a);
    assert!(
        super::redcard::holds(&whole, "port the widgets"),
        "the brief the spawn carried is not what opened:\n{whole}"
    );
    assert!(
        super::redcard::holds(&whole, "the `[subagents]` running cap is full"),
        "the row's own reason for waiting is not under the brief:\n{whole}"
    );
    assert!(a.is_open(Surface::Subagents), "p closed the pane");

    a.key(Key::Esc);
    assert!(a.diff_popup.is_none(), "esc left the popup open");
    assert!(
        a.is_open(Surface::Subagents),
        "esc took the pane with the popup"
    );

    // And Enter on that same row is the page: the brief whole, the daemon's reason, and no trip the
    // store refuses. The pane closes behind it, and esc brings the pane back.
    assert_eq!(
        a.key(Key::Enter),
        None,
        "Enter asked the daemon for a session a queued child does not have: {:?}",
        a.queued
    );
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "Enter on a queued child landed nowhere: {:?}",
        a.notice.clone().unwrap_or_default()
    );
    assert!(
        !a.is_open(Surface::Subagents),
        "entering a queued child left the pane open behind the page"
    );
    let page = a.screen(120, 24).join("\n");
    assert!(
        page.contains("port the widgets"),
        "the page does not hold the brief:\n{page}"
    );
    a.key(Key::Esc);
    assert_eq!(a.child_page, None, "esc left the page up");
    assert!(
        a.is_open(Surface::Subagents),
        "esc did not bring the pane back"
    );
}

/// A queued row with no brief in it is the one queued row that still has nothing to open, and `p`
/// says that rather than opening an empty popup.
#[test]
fn a_queued_child_with_no_brief_says_so_instead_of_opening_nothing() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "queued".into(),
            prompt: "queued: waiting for a place".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    a.key(Key::Char('p'));
    assert!(a.diff_popup.is_none(), "an empty brief opened a popup");
    let notice = a.notice.clone().unwrap_or_default();
    assert!(
        notice.contains("no brief"),
        "the refusal does not say what is missing: {notice:?}"
    );
}

/// A click on a queued child's row reads it, through `p`'s door. A click on any OTHER row is not a
/// read and not a move either: that row's Enter leaves this session, and a click is nobody's way to
/// navigate away from where they are.
#[test]
fn a_click_on_a_queued_child_opens_its_brief_and_on_a_running_one_only_marks() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-q".into(),
            state: "queued".into(),
            prompt: "queued: the cap is full".into(),
            role: "coder".into(),
            task: "port the widgets".into(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-r".into(),
            state: "running".into(),
            prompt: "fix the reader".into(),
            role: "coder".into(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    a.key(Key::CtrlG);
    a.screen(160, 24);
    let stops = a.subagent_stops();
    let queued = stops
        .iter()
        .position(|s| {
            matches!(s, SubStop::Agent(i) if a.subagents.get(*i).is_some_and(|r| r.is_queued()))
        })
        .expect("the queued child is a stop in the pane");
    let running = stops
        .iter()
        .position(|s| {
            matches!(s, SubStop::Agent(i) if a.subagents.get(*i).is_some_and(|r| !r.is_queued()))
        })
        .expect("the running child is a stop in the pane");
    // The row the frame drew for a stop, off the frame's own record: the click is aimed by it.
    let row_of = |a: &App, k: usize| {
        a.hits
            .iter()
            .find(|h| matches!(h.target, Target::Surface(Surface::Subagents)))
            .and_then(|h| h.stops.iter().find(|(_, s)| *s == k))
            .map(|(y, _)| *y)
            .expect("the pane records its rows for the click")
    };

    let y = row_of(&a, queued);
    a.key(Key::Click { x: 10, y: y as u16 });
    assert!(
        a.diff_popup.is_some(),
        "a click on the queued row opened nothing"
    );
    let whole = super::redcard::popup_text(&mut a);
    assert!(super::redcard::holds(&whole, "port the widgets"), "{whole}");
    a.key(Key::Esc);

    a.screen(160, 24);
    let y = row_of(&a, running);
    a.key(Key::Click { x: 10, y: y as u16 });
    assert!(
        a.diff_popup.is_none(),
        "a click on a running row opened a popup instead of marking it"
    );
    assert_eq!(a.subagents_sel, running, "the click did not mark the row");
    assert!(
        a.is_open(Surface::Subagents),
        "a click on a running row left the pane"
    );
}

/// The composer's top edge as the last frame drew it: the row, and the frame's record of where its count
/// labels are. The record is read off rano's line and a click is aimed by it, so it is checked against the words
/// on the drawn row itself.
fn top_edge(a: &mut App) -> (String, crate::app::BoxTopHits) {
    let screen = a.screen(100, 24);
    let hits = a
        .box_top_hits
        .expect("the frame drew the composer's top edge");
    let row = screen
        .get(hits.row)
        .expect("the recorded edge row is in the frame")
        .clone();
    (row, hits)
}

/// Two readings of where a label is must agree: the frame's record, off rano's line, and the words found on the
/// drawn row with its escapes dropped (`drawn_span`) - so a row built of several looks does not move a label.
fn the_labels_are_where_the_frame_recorded_them(
    row: &str,
    hits: &crate::app::BoxTopHits,
    subagents: &str,
    jobs: &str,
) {
    for (at, label) in [(hits.subagents, subagents), (hits.jobs, jobs)] {
        let at = at.unwrap_or_else(|| panic!("no click target for `{label}` on {row:?}"));
        assert_eq!(
            crate::ui::screen::drawn_span(row, label),
            Some(at),
            "`{label}` is not on the drawn row where the frame recorded it: {row:?}"
        );
    }
}

/// The count on the composer's top edge splits the live children in two: running is progress and green, and a
/// child parked on the `[subagents]` cap is its own yellow fact. The two add up to the live children there
/// are, the label stays where a click expects it, and with nothing parked the line names the running ones only.
#[test]
fn the_count_splits_the_running_children_from_the_parked_ones() {
    let mut a = app();
    a.cfg.color = true;
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(jobs_frame("s", vec![daemon_job("j1", "cargo build", true)]));
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));

    // A child running and a job running, nothing parked: exactly the line there was, in green.
    let (green, hits) = top_edge(&mut a);
    assert!(
        green.contains(&format!("{}1 subagent running{}", sgr::GREEN, sgr::RESET)),
        "a working child is not drawn as progress: {green:?}"
    );
    assert!(
        green.contains(&format!("{}1 job running{}", sgr::YELLOW, sgr::RESET)),
        "a running job is not drawn as work in progress: {green:?}"
    );
    assert!(
        !green.contains("queued"),
        "a parked count with nothing parked: {green:?}"
    );
    the_labels_are_where_the_frame_recorded_them(
        &green,
        &hits,
        "1 subagent running",
        "1 job running",
    );

    // A second child, parked on the cap. The running count stays green and does not swallow it: the parked
    // one is its own fact, in yellow, and the two still add up to the live children there are.
    a.apply(ServerFrame::Event(env(
        2,
        child_event("s-sub-2", "queued", None),
    )));
    let (split, hits) = top_edge(&mut a);
    assert!(
        split.contains(&format!("{}1 subagent running{}", sgr::GREEN, sgr::RESET)),
        "the running count is not green beside a parked child: {split:?}"
    );
    assert!(
        split.contains(&format!("{}1 subagent queued{}", sgr::YELLOW, sgr::RESET)),
        "a parked child is not its own fact: {split:?}"
    );
    assert_eq!(
        a.subagents.iter().filter(|s| !s.is_finished()).count(),
        2,
        "two live children: one running, one parked"
    );
    the_labels_are_where_the_frame_recorded_them(
        &split,
        &hits,
        "1 subagent running · 1 subagent queued",
        "1 job running",
    );

    // The words are the same with the colour off, escape for escape dropped.
    a.cfg.color = false;
    let (plain, _) = top_edge(&mut a);
    let words = |row: &str| {
        crate::app::keyhints::cells(row)
            .into_iter()
            .filter(|c| *c != '\0')
            .collect::<String>()
    };
    assert_eq!(words(&split), plain, "the colour changed the count's words");

    // The running child finishes: nothing runs and one is parked, so the parked count is the label - the
    // edge's subagent fact stays where a click expects it.
    a.cfg.color = true;
    a.apply(ServerFrame::Event(env(
        3,
        child_event("s-sub-1", "done", Some("3529 files")),
    )));
    let (parked, hits) = top_edge(&mut a);
    assert!(
        parked.contains(&format!("{}1 subagent queued{}", sgr::YELLOW, sgr::RESET)),
        "the parked count alone: {parked:?}"
    );
    assert!(
        !parked.contains("subagent running"),
        "a running count with nothing running: {parked:?}"
    );
    the_labels_are_where_the_frame_recorded_them(
        &parked,
        &hits,
        "1 subagent queued",
        "1 job running",
    );

    // And it is the door the running count is: a click on it opens the pane.
    let (col, w) = hits
        .subagents
        .expect("the parked count is recorded as the label");
    a.key(Key::Click {
        x: (col + w / 2) as u16,
        y: hits.row as u16,
    });
    assert!(
        a.is_open(Surface::Subagents),
        "a click on the parked count did not open the pane"
    );
    a.key(Key::CtrlG);
    assert!(
        !a.is_open(Surface::Subagents),
        "ctrl-g did not close the pane the click opened"
    );

    // The parked child is given its place and opens: it runs, the parked fact goes, and the count is the line
    // it was.
    a.apply(ServerFrame::Event(env(
        4,
        child_event("s-sub-2", "opening", None),
    )));
    let (back, hits) = top_edge(&mut a);
    assert!(
        back.contains(&format!("{}1 subagent running{}", sgr::GREEN, sgr::RESET)),
        "a child that got its place: {back:?}"
    );
    assert!(
        !back.contains("queued"),
        "a parked count with nothing parked: {back:?}"
    );
    the_labels_are_where_the_frame_recorded_them(
        &back,
        &hits,
        "1 subagent running",
        "1 job running",
    );
}

/// With one child running and one parked, the click target is the whole run of subagent facts - the running
/// count, the ` · ` and the parked count - so a click on the parked half opens the pane as one on the running
/// half does: the label is not the running count alone, with a half beside it that opens nothing.
#[test]
fn a_click_on_the_parked_count_beside_a_running_one_opens_the_pane() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        child_event("s-sub-1", "running", None),
    )));
    a.apply(ServerFrame::Event(env(
        2,
        child_event("s-sub-2", "queued", None),
    )));
    let (row, hits) = top_edge(&mut a);
    let parked = crate::ui::screen::drawn_span(&row, "1 subagent queued")
        .unwrap_or_else(|| panic!("the parked count is not drawn whole on the edge: {row:?}"));

    a.key(Key::Click {
        x: (parked.0 + parked.1 / 2) as u16,
        y: hits.row as u16,
    });
    assert!(
        a.is_open(Surface::Subagents),
        "a click on the parked count opened nothing: the label is {:?}, the parked count at {parked:?} on {row:?}",
        hits.subagents
    );

    // The label is the run: from the running count's first column to the parked count's last.
    let running = crate::ui::screen::drawn_span(&row, "1 subagent running")
        .unwrap_or_else(|| panic!("the running count is not drawn whole on the edge: {row:?}"));
    assert_eq!(
        hits.subagents,
        Some((running.0, parked.0 + parked.1 - running.0)),
        "the label is not the two facts as one run on {row:?}"
    );
}

/// Five live children, two of them parked on the cap: `3 subagents running · 2 subagents queued` - the running
/// count green and ahead, the parked one yellow behind it - and the two are the live children there are. The job
/// beside them keeps its own fact and its look.
#[test]
fn five_live_children_are_three_running_and_two_queued_on_the_edge() {
    let mut a = app();
    a.cfg.color = true;
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(jobs_frame("s", vec![daemon_job("j1", "cargo build", true)]));
    // An `opening` child has its place and is still getting there, so it runs: only the cap parks.
    for (seq, id, state) in [
        (1, "s-sub-1", "running"),
        (2, "s-sub-2", "queued"),
        (3, "s-sub-3", "running"),
        (4, "s-sub-4", "queued"),
        (5, "s-sub-5", "opening"),
    ] {
        a.apply(ServerFrame::Event(env(seq, child_event(id, state, None))));
    }
    let (row, hits) = top_edge(&mut a);
    let running = format!("{}3 subagents running{}", sgr::GREEN, sgr::RESET);
    let queued = format!("{}2 subagents queued{}", sgr::YELLOW, sgr::RESET);
    assert!(row.contains(&running), "three running, in green: {row:?}");
    assert!(row.contains(&queued), "two parked, in yellow: {row:?}");
    assert!(
        row.find(&running) < row.find(&queued),
        "the parked count does not follow the running one: {row:?}"
    );
    assert!(
        !row.contains("5 subagent"),
        "the parked ones are counted as running: {row:?}"
    );
    assert!(
        row.contains(&format!("{}1 job running{}", sgr::YELLOW, sgr::RESET)),
        "the job's fact moved: {row:?}"
    );
    assert_eq!(
        a.subagents.iter().filter(|s| !s.is_finished()).count(),
        5,
        "five live children"
    );
    the_labels_are_where_the_frame_recorded_them(
        &row,
        &hits,
        "3 subagents running · 2 subagents queued",
        "1 job running",
    );
}

/// The pane's marks follow the count's rule. A running child's `[~]` is green, because a child that is getting
/// somewhere is not a problem to be told about; a queued child's `[ ]` stays yellow, because one parked on the
/// `[subagents]` cap is the live state that is not progress. The count above the composer says the same.
#[test]
fn a_running_childs_mark_is_green_and_a_queued_childs_mark_stays_yellow() {
    let mut a = app();
    a.cfg.color = true;
    let p = a.cfg.palette();
    let green = crate::ui::severity::role(Some(letibot_sessionlog::pane::Role::Success));
    let yellow = crate::ui::severity::role(Some(letibot_sessionlog::pane::Role::Pending));
    let child = |seq: u64, id: &str, state: &str, task: &str| {
        ServerFrame::Event(env(
            seq,
            SessionEvent::Subagent {
                subagent_id: id.into(),
                state: state.into(),
                prompt: task.into(),
                role: "coder".into(),
                task: task.into(),
                model: String::new(),
                answer: None,
                slug: String::new(),
            },
        ))
    };
    let row_of = |a: &mut App, task: &str| -> String {
        let rows = a.subagents_lines(120);
        let at = a.subagents_stop_rows.clone();
        at.iter()
            .filter_map(|r| rows.get(*r))
            .find(|r| r.contains(task))
            .cloned()
            .unwrap_or_else(|| panic!("no row for `{task}`: {rows:#?}"))
    };
    a.apply(child(1, "s-sub-1", "running", "port the widgets"));

    // One child, running: its mark is green and so is the count. Nothing is the matter.
    let running = row_of(&mut a, "port the widgets");
    assert!(
        running.contains(&p.paint(green, "[~]")),
        "the running mark is not green: {running:?}"
    );
    assert!(
        !running.contains(&p.paint(yellow, "[~]")),
        "the running mark is still yellow: {running:?}"
    );
    let (edge, _) = top_edge(&mut a);
    assert!(
        edge.contains(&format!("{}1 subagent running{}", sgr::GREEN, sgr::RESET)),
        "the count beside a running child: {edge:?}"
    );

    // A second child, parked on the cap: its mark is the queued one and it stays yellow, the running child's
    // stays green, and the count says the same - the running one green, the parked one its own yellow fact.
    a.apply(child(2, "s-sub-2", "queued", "port the library"));
    let queued = row_of(&mut a, "port the library");
    assert!(
        queued.contains(&p.paint(yellow, crate::ui::panes::subagents::QUEUED_MARK)),
        "the queued mark is not yellow: {queued:?}"
    );
    let running = row_of(&mut a, "port the widgets");
    assert!(
        running.contains(&p.paint(green, "[~]")),
        "the running mark is not green beside a parked child: {running:?}"
    );
    let (edge, _) = top_edge(&mut a);
    assert!(
        edge.contains(&format!("{}1 subagent running{}", sgr::GREEN, sgr::RESET))
            && edge.contains(&format!("{}1 subagent queued{}", sgr::YELLOW, sgr::RESET)),
        "the count beside a parked child: {edge:?}"
    );
}

/// The pane says which model each child runs on, and it says the one the child is on NOW: a child
/// reports its own model moves as an event that names the model and nothing else - its prompt, its
/// role, its state and its answer are the parent's to publish - so a head that let an empty field
/// erase what it knew would blank the row (or drop it) at the moment the model became right.
#[test]
fn the_subagents_pane_says_which_model_each_child_runs_on() {
    let mut a = app();
    a.session_id = "s".into();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "port the widgets".into(),
            role: "coder".into(),
            task: "port the widgets".into(),
            model: "local".into(),
            answer: None,
            slug: "port".into(),
        },
    )));
    // The child switched ITSELF (`/models` at the child), so the daemon published the new model
    // with nothing else said.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: String::new(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: "glm-coding/glm-5.4".into(),
            answer: None,
            slug: String::new(),
        },
    )));
    assert_eq!(a.subagents.len(), 1, "no second row, and none dropped");
    let row = &a.subagents[0];
    assert_eq!(row.model, "glm-coding/glm-5.4", "the model moved");
    assert_eq!(row.state, "running", "the state was not said, so it stands");
    assert_eq!(row.prompt, "port the widgets", "and neither was the prompt");
    assert_eq!(row.role, "coder", "nor the role");
    assert_eq!(row.slug, "port", "nor the name");
    let rows = a.subagents_lines(120).join("\n");
    assert!(
        rows.contains("on glm-coding/glm-5.4"),
        "the child's model is not on its row: {rows}"
    );
    assert!(
        !rows.contains("on local"),
        "and the model it STARTED on is gone: {rows}"
    );
    assert!(
        rows.contains("port the widgets") && rows.contains("[~]"),
        "the row still says what it was asked and that it is running: {rows}"
    );
    // And the fact the pane draws is the daemon's own: the view it is built from carries it.
    assert_eq!(
        a.subagents_view().agents[0].model,
        "glm-coding/glm-5.4",
        "the row handed to the drawing names the model"
    );
    // A model-only event for a child this head never saw spawn draws no row: it would be a child
    // with no prompt, no state and no name.
    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::Subagent {
            subagent_id: "s-stranger".into(),
            state: String::new(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: "glm-coding/glm-5.4".into(),
            answer: None,
            slug: String::new(),
        },
    )));
    assert_eq!(a.subagents.len(), 1, "a model alone is not a subagent");
}

/// A `done` this head never heard: it saw the child start, then attached again after the child
/// answered. The store's last row is the answer and no turn is generating, so the row is done and
/// the count above the composer does not call it running.
#[test]
fn a_running_row_whose_store_ends_in_an_answer_is_done() {
    use letibot_sessionlog::StoredEnd;
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "load the bigger dataset".into(),
            role: "coder".into(),
            task: "load10".into(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    let mut family = a_family();
    family[1].status.running = false;
    family[1].stored_end = Some(StoredEnd::Answered {
        first_line: "Loaded: 12000000 edges.".into(),
    });
    a.apply(hello("s", family, Hub::new("s").snapshot()));
    assert_eq!(a.subagents[0].state, "done");
    assert_eq!(
        a.subagents[0].answer.as_deref(),
        Some("Loaded: 12000000 edges.")
    );
    assert!(
        !a.box_top(100).0.contains("subagent running"),
        "a child that answered is counted as running"
    );
}

/// A child WOKEN for a later turn is running with the PREVIOUS turn's answer still on its row.
/// `status.running` is round-level - false for the whole of a round's tool calls - so the triple
/// (*the row says running*, *it carries an answer*, *no round is generating*) is a finished child
/// only while the store's last row is not a turn in flight. This is the operator's row: a woken
/// child writing its spill directory, drawn as finished and missing from the count above the
/// composer.
#[test]
fn a_running_row_with_an_answer_and_a_turn_in_flight_is_not_retired() {
    use letibot_sessionlog::StoredEnd;
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false)],
        Hub::new("s").snapshot(),
    ));
    // The first turn: an answer, which stays on the row.
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "done".into(),
            prompt: "the first answer".into(),
            role: "coder".into(),
            task: "load10".into(),
            model: String::new(),
            answer: Some("the first answer".into()),
            slug: String::new(),
        },
    )));
    // And the later turn, announced the way the daemon announces it: the state moves, nothing else.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: String::new(),
        },
    )));
    // The list, cut while the child was in a tool call: no round generating, and its last row a
    // tool call rather than an answer.
    let mut family = a_family();
    family[1].status.running = false;
    family[1].stored_end = Some(StoredEnd::MidTurn);
    a.apply(hello("s", family, Hub::new("s").snapshot()));
    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-1")
        .expect("the child's row");
    assert_eq!(
        row.state, "running",
        "a child with a turn in flight was retired as finished"
    );
    assert_eq!(
        row.answer.as_deref(),
        Some("the first answer"),
        "and the answer it did give is still its subtitle"
    );
    assert!(
        a.box_top(100).0.contains("1 subagent running"),
        "a working child is counted above the composer: {}",
        a.box_top(100).0
    );
}

/// The child's life as the DAEMON publishes it: the spawn named the brief, and the turn that ended
/// over a job of its own named only the wait - and the fold REPLACES a child's row rather than
/// merging it, so a head that took the tree from a `Hello` had no brief left. `stopped` carries it
/// one publish further, to the word a `job_kill` leaves, which says nothing about either.
fn publish_a_child_on_its_job(hub: &Hub, stopped: bool) {
    hub.publish(SessionEvent::Subagent {
        subagent_id: "s-sub-1".into(),
        state: "running".into(),
        prompt: "port the widgets".into(),
        role: "coder".into(),
        task: "port the widgets".into(),
        model: String::new(),
        answer: None,
        slug: "port-widgets".into(),
    });
    hub.publish(SessionEvent::Subagent {
        subagent_id: "s-sub-1".into(),
        state: "held".into(),
        prompt: "waiting on 1 job(s) it started: `j71070`".into(),
        role: String::new(),
        task: String::new(),
        model: String::new(),
        answer: None,
        slug: "port-widgets".into(),
    });
    if stopped {
        hub.publish(SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "stopping".into(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: "port-widgets".into(),
        });
    }
}

fn a_child_held_over_its_job() -> Snapshot {
    let hub = Hub::new("s");
    publish_a_child_on_its_job(&hub, false);
    hub.snapshot()
}

/// The same child with the stop reached it. The session is still open - the stop closes nothing -
/// so this row is one a head can sit in, which is what `enter_opens_a_stopping_childs_session`
/// goes to the frame to prove.
fn a_child_stopped_on_its_job() -> Snapshot {
    let hub = Hub::new("s");
    publish_a_child_on_its_job(&hub, true);
    hub.snapshot()
}

/// A session with one landed row of its own conversation, so a test can tell WHICH screen it is
/// looking at: the head's rows are replaced by a `Hello`, so a line named here is on the screen
/// only if the switch landed and the frame is this session's.
fn a_session_speaking(session: &str, line: &str) -> Snapshot {
    let hub = Hub::new(session);
    hub.publish(testing::appended("s.1", "user"));
    hub.publish(testing::content("s.1", line));
    hub.snapshot()
}

/// The daemon's list, cut while the child sat on its job: no turn generating, and the session titled
/// by the brief's first line, which is what the store holds for a child.
fn a_held_child_list() -> Vec<SessionBrief> {
    let mut list = a_family();
    list[1].status.running = false;
    list[1].title = "port the widgets".into();
    list[1].slug = "port-widgets".into();
    list
}

/// A child waiting on a job of its own drew its WAIT as the row's TITLE: the event that parks it
/// carries the wait in `prompt` and says nothing about the brief, and the head's overlay of the
/// daemon's list backfilled the child's name but never its title. The title is the brief, as a
/// running child's row has it; the wait is the child's own line under the row.
#[test]
fn a_waiting_childs_row_keeps_its_task_as_the_title() {
    let mut a = app();
    a.apply(hello("s", a_held_child_list(), a_child_held_over_its_job()));

    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-1")
        .expect("the held child's row");
    assert!(
        row.held_for().is_some(),
        "the child is not drawn as held: {row:?}"
    );

    a.key(Key::CtrlG);
    let rows = a.subagents_lines(120);
    let at = a.subagents_stop_rows.clone();
    let title = rows.get(at[0]).cloned().unwrap_or_default();
    assert!(
        title.contains("port the widgets"),
        "the row's title is not the brief: {rows:#?}"
    );
    assert!(
        !title.contains("waiting on"),
        "the wait is drawn as the title: {title:?}"
    );

    // And the wait is said where it belongs: the child's own line under its row.
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("waiting on 1 job(s) it started: j71070"),
        "the pane does not say what the child waits for:\n{screen}"
    );
}

/// Enter on a STOPPING child's row goes in exactly as on a running one, and the FRAME is the proof:
/// the switch seats the head and what it draws is the child's transcript, which is what a person
/// watching a winding-down child came for. The session going away under a seated head is handled
/// by KEEPING the view when it ends (`a_bye_on_a_childs_view_keeps_the_conversation`).
/// The key asks the VIEW door - `Switch`, the one that attaches to a hub and never opens a
/// session - so a child that ended between the row's publish and the key lands on its page
/// (`enter_never_signals_the_child_it_opens`) instead of being reopened.
#[test]
fn enter_opens_a_stopping_childs_session() {
    // The parent's own view, with one row of its own conversation under the children: the screen
    // the head is on its way out of, and the one that must not still be there after the Hello.
    let parent = Hub::new("s");
    publish_a_child_on_its_job(&parent, true);
    parent.publish(testing::appended("s.1", "user"));
    parent.publish(testing::content(
        "s.1",
        "the parent's own row, of the screen being left",
    ));

    let mut a = app();
    a.apply(hello("s", a_held_child_list(), parent.snapshot()));
    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-1")
        .expect("the stopped child's row");
    assert_eq!(
        row.state, "stopping",
        "the premise: the row is one a `job_kill` reached: {row:?}"
    );

    a.key(Key::CtrlG);
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Switch("s-sub-1".into())),
        "Enter refused a stopping child, which has a session to sit in: {:?}",
        a.notice.clone().unwrap_or_default()
    );
    // The row's state and the door say the same thing now, and neither is a resume: Enter is a
    // view, and a view that cannot land must not open what it looked at.
    assert!(
        !a.queued
            .iter()
            .any(|x| matches!(x, Action::ResumeSession(_))),
        "Enter on a child asked the store door, which opens a session: {:?}",
        a.queued
    );
    assert!(!a.is_open(Surface::Subagents), "switching closes the pane");

    // The daemon's answer to the switch. The FRAME is the proof, not the action's word: the head
    // is seated in the child, and what it draws is the child's conversation and not the one it
    // was looking at a moment ago.
    a.apply(hello(
        "s-sub-1",
        a_held_child_list(),
        a_session_speaking(
            "s-sub-1",
            "the child's own row: the reader is at line forty",
        ),
    ));
    assert_eq!(a.session_id, "s-sub-1", "the switch did not seat the head");
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("the child's own row"),
        "the switch landed and the frame is not the child's conversation:\n{screen}"
    );
    assert!(
        !screen.contains("the parent's own row"),
        "the frame still holds the session the head left:\n{screen}"
    );
}

/// Enter on a child the DAEMON CLOSED. A close sends no `Sessions` frame, so the head still holds
/// the row as live. Enter asks the VIEW door (`Switch`), which cannot open a session; the daemon's
/// `REJECT_UNKNOWN_SESSION` lands the head on the child's PAGE. Reopening is the pane's `O`.
#[test]
fn enter_on_a_child_the_daemon_closed_lands_on_its_page_and_the_pane_reopens_it() {
    let mut a = app();
    a.apply(hello("s", a_held_child_list(), a_child_held_over_its_job()));
    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-1")
        .expect("the parked child's row");
    assert_eq!(row.state, "held", "the premise: {row:?}");
    // The premise the base's reading cannot see past: nothing told this head about the close, so its
    // own list still carries the child as a session the daemon holds.
    assert!(
        a.sessions
            .iter()
            .any(|b| b.session_id == "s-sub-1" && b.live),
        "the fixture must leave the stale live row a daemon's close leaves behind: {:?}",
        a.sessions
    );

    a.key(Key::CtrlG);
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Switch("s-sub-1".into())),
        "Enter on a child did not ask the view door: {:?}",
        a.notice.clone().unwrap_or_default()
    );
    assert!(
        !a.queued
            .iter()
            .any(|x| matches!(x, Action::ResumeSession(_))),
        "Enter on a child asked the store door, which opens a closed session as a side effect \
         of the person looking at its row: {:?}",
        a.queued
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        !said.contains("from the store"),
        "a child's wait promised a store read for a child that may be live: {said:?}"
    );

    // The daemon's refusal of the switch: the hub is gone. The key lands on the page.
    a.apply(ServerFrame::Rejected {
        client_request_id: "switch:s-sub-1".into(),
        reason: "no such session \"s-sub-1\"".into(),
        expected_seq: 0,
        actual_seq: 4,
    });
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "the refused view left the person nowhere: {:?}",
        a.notice.clone().unwrap_or_default()
    );
    assert_eq!(
        a.session_id, "s",
        "the page moved the head out of its session"
    );
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("port the widgets"),
        "the page does not show what the head holds of the child:\n{screen}"
    );
    assert!(
        !screen.contains("no such session"),
        "the key dead-ended on the daemon's refusal:\n{screen}"
    );

    // `esc` gives the parent back with the cursor on the row Enter started from, and `O` - the
    // explicit reopen - asks the store door, the capability nothing deleted.
    a.key(Key::Esc);
    assert!(
        a.is_open(Surface::Subagents),
        "esc did not return to the pane"
    );
    assert_eq!(
        a.key(Key::Char('O')),
        Some(Action::ResumeSession("s-sub-1".into())),
        "`O` on the child's row did not ask the store door: {:?}",
        a.notice.clone().unwrap_or_default()
    );
}

/// What Enter does NOT do on the way out of the pane: wake the child it lands on. An attach is a
/// seat, so the head asks for the switch and nothing else - and for the two states with no session on
/// the daemon yet it asks for nothing at all, since the page is a view. Asserted through the door the
/// driver drains, with the `Hello`'s own bootstrap reads as the control that the door is a live one.
#[test]
fn an_enter_queues_no_message_and_no_prompt() {
    for state in ["running", "held", "stopping", "queued", "opening"] {
        // The two rows with no session behind them land on the page instead of a trip; which of the
        // two it was is not the point here - that neither sends anything is.
        let no_session = matches!(state, "queued" | "opening");
        let mut a = app();
        a.apply(hello(
            "s",
            vec![brief("s", "parent", true)],
            Hub::new("s").snapshot(),
        ));
        a.apply(ServerFrame::Event(env(
            1,
            SessionEvent::Subagent {
                subagent_id: "s-sub-1".into(),
                state: state.into(),
                prompt: if state == "queued" {
                    "queued: the `[subagents]` running cap is full".into()
                } else {
                    "waiting on 1 job(s) it started: `j71070`".into()
                },
                role: "coder".into(),
                task: "port the widgets".into(),
                model: String::new(),
                answer: None,
                slug: "port-widgets".into(),
            },
        )));
        // The control: a frame does queue into this door, so an empty answer after the key means
        // the key queued nothing and not that the door carries nothing.
        let boot = a.take_actions();
        assert!(
            !boot.is_empty(),
            "the premise: the door a frame queues into is not always empty ({state}): {boot:?}"
        );

        a.key(Key::CtrlG);
        let went = a.key(Key::Enter);
        let sent = a.take_actions();
        if no_session {
            assert_eq!(
                went, None,
                "Enter sent the daemon a request for a {state} child's session, which it does not have"
            );
        } else {
            // The VIEW door: `Switch`, which attaches to a hub the daemon holds and refuses one it
            // does not - and opens NOTHING on the way. The store door (`ResumeSession`) is `O`'s:
            // a person looking at a row must not be the act that reopens a session.
            assert_eq!(
                went,
                Some(Action::Switch("s-sub-1".into())),
                "Enter did not ask the view door for a {state} child, so there is nothing to say about what else it sent"
            );
        }
        assert!(
            sent.is_empty(),
            "Enter sent {sent:?} beside the switch of a {state} child: an attach is a seat, and a \
             prompt, a read or an interrupt is a wake"
        );
        assert!(
            a.sub_out_pending.is_none(),
            "Enter armed a subagent output read for a {state} child: that ask is `p`'s"
        );
        assert!(
            a.editor.text().is_empty(),
            "Enter left words in the composer, which the next submit would send as a prompt"
        );
    }
}

/// A stopped child's row, titled, both ways it can arrive. The stop says nothing (`publish_stopping`
/// sends an empty `prompt` and `task`), so an empty field is NOT said and the row keeps what the
/// hold left - the WAIT - on every path: the daemon's snapshot merges a child's row per field
/// (`SubagentView::said`), exactly as this head's own live fold does. The row's text is then the
/// daemon's list, whose title `fold_subagents` backfills, and the title rule refuses a state
/// sentence as a title, so the wait is never what a person reads as the task.
#[test]
fn a_stopped_childs_row_is_titled_and_never_by_its_states_words() {
    // The head that attached after the stop: the snapshot's fold carries the hold and the stop, and
    // the stop's empty prompt leaves the hold's wait standing under the list's title.
    let mut a = app();
    a.apply(hello(
        "s",
        a_held_child_list(),
        a_child_stopped_on_its_job(),
    ));
    let row = a
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-1")
        .expect("the stopped child's row");
    assert_eq!(row.state, "stopping", "the premise: {row:?}");
    assert!(
        row.prompt.contains("waiting on 1 job(s)"),
        "the stop said nothing, so the hold's wait stands: {row:?}"
    );
    assert_eq!(
        row.task, "port the widgets",
        "the list's title did not backfill a row the fold left with no brief"
    );
    a.key(Key::CtrlG);
    let rows = a.subagents_lines(120);
    let at = a.subagents_stop_rows.clone();
    let title = rows.get(at[0]).cloned().unwrap_or_default();
    assert!(
        title.contains("port the widgets"),
        "the row's title is not the store's title for the child: {rows:#?}"
    );

    // The head that was here for the hold and then saw the stop: the event carries no words, and an
    // empty field is not said - so the LIVE path keeps the wait and the brief the hold left, which
    // is what the snapshot path above keeps too. Two paths, one answer.
    let mut b = app();
    b.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        a_child_held_over_its_job(),
    ));
    b.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "stopping".into(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: "port-widgets".into(),
        },
    )));
    let row = b
        .subagents
        .iter()
        .find(|s| s.session_id == "s-sub-1")
        .expect("the stopped child's row");
    assert_eq!(row.state, "stopping");
    assert!(
        row.prompt.contains("waiting on") && row.task == "port the widgets",
        "the premise: the stop said nothing, so the hold's wait and brief both stand: {row:?}"
    );
    b.key(Key::CtrlG);
    let rows = b.subagents_lines(120);
    let at = b.subagents_stop_rows.clone();
    let title = rows.get(at[0]).cloned().unwrap_or_default();
    assert!(
        !title.contains("waiting on"),
        "a state sentence titles a child's row: {title:?}"
    );
    assert!(
        title.contains("port the widgets"),
        "the title is not the brief the row holds: {rows:#?}"
    );
}

/// The line Enter is made of, as ONE table: every state whose row may have a session behind it goes
/// through, and the proof is the FRAME the switch leaves - the child's own conversation, and not the
/// screen being left. `queued` and `opening` have no session for the daemon to answer with and open
/// the child's page instead, which the tests below and `enter_on_a_queued_child_lands_on_its_page`
/// pin. `stopping` goes in with the rest: its session is live until the thread ends, and when it
/// ends under a seated head the view stays (see `a_bye_on_a_childs_view_keeps_the_conversation`).
#[test]
fn enter_goes_into_every_state_that_has_a_session() {
    for state in ["running", "held", "stopping"] {
        // The parent speaks a line of its own, so the frame the head lands on can be told from the
        // one it was on its way out of.
        let parent = Hub::new("s");
        parent.publish(testing::appended("s.1", "user"));
        parent.publish(testing::content(
            "s.1",
            "the parent's own row, of the screen being left",
        ));
        let mut a = app();
        a.apply(hello(
            "s",
            vec![brief("s", "parent", true)],
            parent.snapshot(),
        ));
        // The row as a later publish leaves it: the state and the daemon's words about it, and no
        // brief - a row that has a session is read from the session, not from its spawn.
        let (prompt, task) = (
            "waiting on 1 job(s) it started: `j71070`".to_string(),
            String::new(),
        );
        a.apply(ServerFrame::Event(env(
            1,
            SessionEvent::Subagent {
                subagent_id: "s-sub-1".into(),
                state: state.into(),
                prompt,
                role: "coder".into(),
                task,
                model: String::new(),
                answer: None,
                slug: "port-widgets".into(),
            },
        )));
        a.key(Key::CtrlG);
        let went = a.key(Key::Enter);
        let said = a.notice.clone().unwrap_or_default();
        assert_eq!(
            went,
            Some(Action::Switch("s-sub-1".into())),
            "Enter did not switch a {state} child: {said:?}"
        );
        assert!(
            !a.queued
                .iter()
                .any(|x| matches!(x, Action::ResumeSession(_))),
            "Enter on a {state} child asked the store door, which opens sessions: {:?}",
            a.queued
        );
        assert!(
            !a.is_open(Surface::Subagents),
            "entering a {state} child left the pane open behind the switch"
        );
        assert!(
            a.diff_popup.is_none(),
            "Enter on a {state} child opened a popup instead of going into the child"
        );
        assert!(
            !said.contains("nothing to attach to yet"),
            "Enter answered a {state} child with a refusal: {said:?}"
        );

        // The frame, not the action's word: the head is seated in the child and what it draws is the
        // child's conversation. A refusal leaves `fetching` on the session being left and the parent's
        // row on the screen, so this is the assertion that says the key went.
        let mine = format!("the {state} child's own row: the reader is at line forty");
        a.apply(hello(
            "s-sub-1",
            vec![brief("s", "parent", true)],
            a_session_speaking("s-sub-1", &mine),
        ));
        assert_eq!(
            a.session_id, "s-sub-1",
            "the switch of a {state} child did not seat the head"
        );
        let screen = a.screen(120, 24).join("\n");
        assert!(
            screen.contains(&mine),
            "the switch landed and the frame is not the {state} child's conversation:\n{screen}"
        );
        assert!(
            !screen.contains("the parent's own row"),
            "the frame still holds the session the head left:\n{screen}"
        );
    }
}

/// The rule the pane is built on, as ONE table: Enter opens the child's view and signals nothing.
/// What the key queues is the view door (`Switch`, which attaches to a hub the daemon holds) or
/// nothing at all (the page states, where there is no hub to attach to) - never the store's reopen,
/// an interrupt, a stop, a prompt or a read. And the row's own state word after the key is the word
/// before it: a person reading a child is not the act that changes it. Reopening is the pane's
/// `O`, and the view surviving a child that ends under a seated head is
/// `a_bye_on_a_childs_view_keeps_the_conversation`.
#[test]
fn enter_never_signals_the_child_it_opens() {
    // (state, the child's own answer, whether the landing is the page rather than a seat)
    for (state, answer, page) in [
        ("running", None, false),
        ("held", None, false),
        ("stopping", None, false),
        (
            "done",
            Some("the widgets are ported; 3529 files touched"),
            true,
        ),
        ("failed", None, true),
        ("queued", None, true),
        ("opening", None, true),
    ] {
        let mut a = a_parent_with_an_unopened_child(
            state,
            "waiting on 1 job(s) it started: `j71070`",
            "port the widgets",
        );
        if let Some(answer) = answer {
            a.apply(ServerFrame::Event(env(
                2,
                SessionEvent::Subagent {
                    subagent_id: "s-sub-1".into(),
                    state: state.into(),
                    prompt: "the widgets are ported".into(),
                    role: String::new(),
                    task: String::new(),
                    model: String::new(),
                    answer: Some(answer.into()),
                    slug: "port-widgets".into(),
                },
            )));
        }
        // The control: the pane's open asks the daemon for something, so an empty door below means
        // the key queued nothing, not that the door carries nothing.
        let boot = a.take_actions();
        assert!(!boot.is_empty(), "the premise ({state}): {boot:?}");
        if matches!(state, "done" | "failed") {
            // A finished row lives under the group header: unfold it and step onto the row, so the
            // key below is pressed over the child and not over the header.
            a.key(Key::Enter);
            a.key(Key::Down);
            assert!(
                matches!(a.subagent_stops()[a.subagents_sel], SubStop::Agent(_)),
                "the cursor did not reach the {state} child's row"
            );
        }

        let went = a.key(Key::Enter);
        let sent = a.take_actions();
        for a in went.iter().chain(sent.iter()) {
            assert!(
                matches!(a, Action::Switch(_)),
                "Enter on a {state} child asked the daemon {a:?}: the only thing the key may ask is \
                 the view's `Switch` - never the store's reopen, an interrupt, a prompt or a read. A \
                 view that lands nowhere must not open, wake, interrupt or stop what it looked at."
            );
        }
        if page {
            assert_eq!(
                went, None,
                "Enter on a {state} child asked the daemon for anything at all"
            );
            assert_eq!(
                a.child_page.as_deref(),
                Some("s-sub-1"),
                "no page for the {state} child: {:?}",
                a.notice.clone().unwrap_or_default()
            );
        } else {
            assert_eq!(
                went,
                Some(Action::Switch("s-sub-1".into())),
                "Enter on a {state} child did not ask the view door"
            );
        }
        let row = a
            .subagents
            .iter()
            .find(|s| s.session_id == "s-sub-1")
            .expect("the child's row");
        assert_eq!(
            row.state, state,
            "Enter changed the child's state word from {state:?}"
        );
    }
}

/// A FINISHED child's Enter lands on the CLOSED page: the answer this head holds, the daemon's
/// sentence, the way out (`esc`) and the way to the full rows (`O`) - and then `O` itself asks the
/// store door, the capability Enter gave up. The reopen is the only key on this pane that may say
/// the store's name to the daemon.
#[test]
fn the_closed_childs_page_holds_the_answer_and_reopen_opens_the_store() {
    let mut a =
        a_parent_with_an_unopened_child("done", "the widgets are ported", "port the widgets");
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "done".into(),
            prompt: "the widgets are ported".into(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: Some("3529 files touched; the old names all stand".into()),
            slug: "port-widgets".into(),
        },
    )));
    a.key(Key::Enter);
    a.key(Key::Down);
    assert_eq!(a.key(Key::Enter), None, "Enter reopened a closed session");
    assert_eq!(a.child_page.as_deref(), Some("s-sub-1"));
    let screen = a.screen(120, 24).join("\n");
    for want in [
        "is closed",
        "3529 files touched",
        "esc gives the parent back",
        "O opens",
    ] {
        assert!(
            screen.contains(want),
            "the closed page does not hold {want:?}:\n{screen}"
        );
    }
    assert!(
        !screen.contains("no such session"),
        "the page dead-ended on the daemon's refusal:\n{screen}"
    );

    // `esc` gives the parent back with the cursor on the row, and `O` there asks the store door -
    // one deliberate key, the same round trip Enter makes to the page.
    a.key(Key::Esc);
    assert!(
        a.is_open(Surface::Subagents),
        "esc did not bring the pane back"
    );
    assert_eq!(
        a.key(Key::Char('O')),
        Some(Action::ResumeSession("s-sub-1".into())),
        "`O` on the finished child's row did not ask the store door: {:?}",
        a.notice.clone().unwrap_or_default()
    );
}

/// A child's session CLOSED under a head seated in it ends the CHILD, not the head: the rows this
/// head holds stay on the screen as a closed view, the composer refuses (a line typed here reaches
/// no session), and `esc` gives the parent back. Enter on a stopping child stays safe because the
/// view survives the child's end.
#[test]
fn a_bye_on_a_childs_view_keeps_the_conversation() {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.apply(hello(
        "s-sub-1",
        a_family(),
        a_session_speaking(
            "s-sub-1",
            "the child's own row: the reader is at line forty",
        ),
    ));
    assert_eq!(a.session_id, "s-sub-1", "the premise: seated in the child");
    let boot = a.take_actions();
    assert!(!boot.is_empty(), "the premise: seating asked the daemon");

    // The child's thread ends, `ChildSessionGuard` removes the session, and the pump's goodbye
    // arrives. A head READING a child holds a view, and a view does not quit: it freezes where it
    // is, where a head at the top of the tree reads the same frame as the daemon leaving and waits
    // for the next one (session.rs pins both).
    a.apply(ServerFrame::Bye {
        reason: "the daemon shutting down".into(),
    });
    assert!(
        !a.should_quit(),
        "the child's session ending ended the head that was reading it"
    );
    assert!(a.farewell().is_none(), "a frozen view is not a farewell");
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("the child's own row"),
        "the rows were taken from under the head:\n{screen}"
    );
    // The status row says whose closed session these rows are and how to leave them; the screen
    // helper draws the transcript, so the row itself is read.
    let line = a.child_page_line().unwrap_or_default();
    assert!(
        line.contains("closed") && line.contains("esc gives"),
        "the status row does not say the view is closed or how to leave it: {line:?}"
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("the child's session has ended"),
        "the head never said what happened to the session it was reading: {said:?}"
    );

    // A line typed into the closed view is held, not sent: the rows on the screen name a session
    // that is gone, and a prompt would run in nothing.
    typed(&mut a, "keep going");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "a prompt left the composer of a closed child view"
    );
    assert_eq!(
        a.editor.text(),
        "keep going",
        "the line was dropped, not held"
    );
    let asked = a.take_actions();
    assert!(
        asked.is_empty(),
        "the closed view asked the daemon for anything: {asked:?}"
    );

    // `esc` gives the parent back - the plain switch up, on the same connection.
    assert_eq!(
        a.key(Key::Esc),
        Some(Action::Switch("s".into())),
        "esc did not climb out of the closed view: {:?}",
        a.notice.clone().unwrap_or_default()
    );
}

/// `M` over a child whose session is closed refuses instead of switching: the card is aimed at the
/// LIVE seat, so a trip that lands on the page would hold a card with nowhere to open. The line says
/// what to press first.
#[test]
fn m_refuses_a_child_whose_session_has_ended() {
    let mut a =
        a_parent_with_an_unopened_child("done", "the widgets are ported", "port the widgets");
    let boot = a.take_actions();
    assert!(!boot.is_empty(), "the premise: the pane's open asked");
    // The done row sits under the group header: unfold and step onto it, so `M` is over the child.
    a.key(Key::Enter);
    a.key(Key::Down);
    assert_eq!(
        a.key(Key::Char('M')),
        None,
        "`M` asked to seat a head in a session the daemon has closed: {:?}",
        a.queued
    );
    assert!(
        a.model_card_for.is_none(),
        "an ask was held for a child with no live session to seat"
    );
    assert!(
        a.is_open(Surface::Subagents),
        "the refusal closed the pane the person was in"
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("closed") && said.contains("O opens it"),
        "the refusal does not say what stops it or what to press: {said:?}"
    );
    assert!(
        a.take_actions().is_empty(),
        "the refusal asked the daemon anyway"
    );
}

/// `O` refuses what the store cannot answer either: a `queued`/`opening` child has no rows anywhere
/// of its own, so the reopen door says so and leaves the person on the row - it does not send the
/// daemon a name it can only refuse.
#[test]
fn reopen_refuses_a_child_the_store_has_no_rows_for_yet() {
    for state in ["queued", "opening"] {
        let mut a =
            a_parent_with_an_unopened_child(state, "waiting for a place", "port the widgets");
        let boot = a.take_actions();
        assert!(
            !boot.is_empty(),
            "the premise ({state}): the pane's open asked"
        );
        assert_eq!(
            a.key(Key::Char('O')),
            None,
            "`O` asked the store for a {state} child's rows, which do not exist: {:?}",
            a.queued
        );
        let said = a.notice.clone().unwrap_or_default();
        assert!(
            said.contains("no rows of its own to open yet"),
            "the {state} refusal does not say why: {said:?}"
        );
        assert!(a.is_open(Surface::Subagents), "the refusal closed the pane");
        assert!(
            a.take_actions().is_empty(),
            "the refusal asked the daemon anyway"
        );
    }
}

/// A parent speaking a line of its own, with one child the daemon has not opened, and the pane up
/// with the cursor on that child's row. The line is what a frame is told by: a page must not draw it,
/// and the conversation that gives way to it must.
fn a_parent_with_an_unopened_child(state: &str, prompt: &str, task: &str) -> App {
    let parent = Hub::new("s");
    parent.publish(testing::appended("s.1", "user"));
    parent.publish(testing::content(
        "s.1",
        "the parent's own row, of the screen being left",
    ));
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "parent", true)],
        parent.snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: state.into(),
            prompt: prompt.into(),
            role: "coder".into(),
            task: task.into(),
            model: String::new(),
            answer: None,
            slug: "port-widgets".into(),
        },
    )));
    a.key(Key::CtrlG);
    a
}

/// Enter on a child the store has no session for lands on the child's PAGE instead of a trip the
/// daemon refuses by name (`no such session in the store`): what the head holds of it - the brief the
/// spawn carried and the daemon's sentence about the cap - drawn where the conversation is drawn, with
/// the head seated where it was. A page is a view, so no trip is asked and no action goes out.
#[test]
fn enter_on_a_queued_child_lands_on_its_page() {
    let mut a = a_parent_with_an_unopened_child(
        "queued",
        "queued: the `[subagents]` running cap is full",
        "port the widgets, and keep the old names",
    );
    assert_eq!(
        a.key(Key::Enter),
        None,
        "Enter asked the daemon for a session a queued child does not have: {:?}",
        a.queued
    );
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "no page for the child: {:?}",
        a.notice.clone().unwrap_or_default()
    );
    assert_eq!(
        a.session_id, "s",
        "a page moved the head out of its session"
    );
    assert!(a.fetching.is_none(), "a page is not a trip in flight");
    assert!(
        !a.queued.iter().any(|a| matches!(
            a,
            Action::Switch(id) | Action::ResumeSession(id) if id == "s-sub-1"
        )),
        "the page queued a trip: {:?}",
        a.queued
    );
    assert!(
        !a.is_open(Surface::Subagents),
        "the page left the pane open behind it"
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("port-widgets") && said.contains("no session"),
        "the notice names no child, or claims a session it did not open: {said:?}"
    );
    let screen = a.screen(120, 24).join("\n");
    for want in [
        "port the widgets",
        "the `[subagents]` running cap is full",
        "has no session yet",
        "esc gives the parent back",
    ] {
        assert!(
            screen.contains(want),
            "the page does not hold {want:?}:\n{screen}"
        );
    }
    assert!(
        !screen.contains("the parent's own row"),
        "the page still draws the conversation it replaced:\n{screen}"
    );
    // The status row names whose page this is, since the body no longer says which session it is, and
    // it carries the daemon's own sentence over the head's one-word reading of the state.
    let line = a.child_page_line().unwrap_or_default();
    assert!(
        line.contains("port-widgets")
            && line.contains("queued")
            && line.contains("running cap is full"),
        "the status row does not name the child or say it waits behind the cap: {line:?}"
    );

    // esc gives the parent back, with the cursor where Enter took it: the page goes, the pane comes
    // back over the parent's conversation, and the row is still the one Enter was pressed on.
    a.key(Key::Esc);
    assert_eq!(a.child_page, None, "esc left the page up");
    assert!(
        a.is_open(Surface::Subagents),
        "esc did not bring the pane back"
    );
    assert_eq!(
        a.up_from.as_deref(),
        Some("s-sub-1"),
        "esc lost the row the page came from"
    );
    assert_eq!(a.session_id, "s", "esc moved the head out of its session");
    // The parent's own conversation is what the page stood in front of: the same key closes the pane,
    // and the row the head never left is on the screen again.
    a.key(Key::Esc);
    assert!(
        !a.is_open(Surface::Subagents),
        "the second esc did not close the pane"
    );
    let back = a.screen(120, 24).join("\n");
    assert!(
        back.contains("the parent's own row"),
        "esc did not give the parent's conversation back:\n{back}"
    );
}

/// A page is not a session to type into. This head is seated in the parent, so a prompt, a `!`
/// command and a slash verb each acted on the wrong session from a screen that named a child: all
/// three are held, with the page's way out said, and the line survives the refusal.
#[test]
fn a_page_for_a_child_with_no_session_holds_every_line() {
    let mut a = a_parent_with_an_unopened_child(
        "queued",
        "queued: waiting for a place",
        "port the widgets",
    );
    a.key(Key::Enter);
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "the page did not open"
    );

    typed(&mut a, "do it now");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "a prompt left the composer while a child's page was the body"
    );
    assert_eq!(
        a.editor.text(),
        "do it now",
        "the line was taken and not held"
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("nothing typed here reaches it"),
        "the refusal does not say what it refuses: {said:?}"
    );

    // An operator command and a slash verb are held by the same rule, which is about the screen and
    // not about the line's first character.
    a.set_composer("! ls");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "an operator command ran from a child's page"
    );
    assert_eq!(a.editor.text(), "! ls", "the command line was not held");
    a.set_composer("/close");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "a slash verb ran from a child's page"
    );
    assert_eq!(a.editor.text(), "/close", "the verb was not held");
    assert_eq!(
        a.session_id, "s",
        "a refusal moved the head or asked the daemon for anything"
    );
}

/// The page is a wait and not a place to live: the frame that gives the child a session takes the
/// page and makes the trip Enter wanted, with no second key, and the line the page held is still
/// there to send.
#[test]
fn the_child_page_gives_way_to_the_conversation_the_moment_the_child_opens() {
    let mut a = a_parent_with_an_unopened_child(
        "queued",
        "queued: waiting for a place",
        "port the widgets",
    );
    a.key(Key::Enter);
    typed(&mut a, "start with the parser");

    // The daemon's own word that the harness is open now.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: "port-widgets".into(),
        },
    )));
    assert_eq!(a.child_page, None, "the page outlived the child's session");
    assert_eq!(
        a.fetching.as_deref(),
        Some("s-sub-1"),
        "the Enter the page stood in for was not asked for"
    );
    assert!(
        a.queued.iter().any(|a| matches!(
            a,
            Action::Switch(id) if id == "s-sub-1"
        )),
        "the page left no trip queued, or not the view door Enter itself asks: {:?}",
        a.queued
    );
    assert_eq!(
        a.editor.text(),
        "start with the parser",
        "giving way lost the line the page held"
    );

    let mine = "the child's own row: the reader is at line forty";
    a.apply(hello(
        "s-sub-1",
        vec![brief("s", "parent", true)],
        a_session_speaking("s-sub-1", mine),
    ));
    assert_eq!(
        a.session_id, "s-sub-1",
        "the trip the page queued did not seat the head"
    );
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains(mine),
        "the frame is not the child's own conversation:\n{screen}"
    );
    assert!(
        !screen.contains("has no session yet"),
        "the page's head row is still drawn:\n{screen}"
    );
    assert_eq!(
        a.child_page_line(),
        None,
        "the status row still says a page is up"
    );
}

/// The deferred Enter belongs to the PAGE and dies with it. A person who pressed Enter on a queued
/// child, read what the page said, and pressed Esc has not asked to be switched anywhere - so when
/// that child opens two minutes later the head must not move them. The page IS the deferral: there is
/// no second flag to clear, and that is exactly why this is pinned, since a flag would be the easy
/// wrong way to build it.
#[test]
fn a_deferred_enter_is_abandoned_when_the_person_leaves_the_page() {
    let mut a = a_parent_with_an_unopened_child(
        "queued",
        "queued: waiting for a place",
        "port the widgets",
    );
    a.key(Key::Enter);
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "the premise: a page is up"
    );
    // The person reads it and walks away.
    a.key(Key::Esc);
    assert_eq!(a.child_page, None, "Esc did not take the page with it");
    assert_eq!(a.fetching, None, "leaving the page asked for a session");

    // The child opens anyway.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: "port-widgets".into(),
        },
    )));
    assert_eq!(
        a.fetching, None,
        "the page's deferred Enter fired for a person who had left it"
    );
    assert!(
        !a.queued.iter().any(|x| matches!(
            x,
            Action::ResumeSession(id) | Action::Switch(id) if id == "s-sub-1"
        )),
        "a trip was queued to a child the person stopped asking for: {:?}",
        a.queued
    );
    assert_ne!(
        a.session_id, "s-sub-1",
        "the head moved to a child nobody entered"
    );
}

/// A child that ends without ever opening has nothing to switch to, so its page stays and says the
/// daemon's last sentence about it rather than the waiting one: the failure is read where the brief
/// is, and the head does not fall back to the parent's screen as though the page had been answered.
#[test]
fn a_page_stays_for_a_child_that_ends_without_opening() {
    let mut a = a_parent_with_an_unopened_child(
        "queued",
        "queued: waiting for a place",
        "port the widgets",
    );
    a.key(Key::Enter);
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "failed".into(),
            prompt: "the worktree was pruned before its turn started".into(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: "port-widgets".into(),
        },
    )));
    assert_eq!(
        a.child_page.as_deref(),
        Some("s-sub-1"),
        "the page left and there is no session anywhere to go to"
    );
    assert!(
        a.fetching.is_none(),
        "a trip was asked for a child that will not open"
    );
    let screen = a.screen(120, 24).join("\n");
    assert!(
        screen.contains("the worktree was pruned before its turn started"),
        "the daemon's ending sentence is not on the page:\n{screen}"
    );
    assert!(
        screen.contains("port the widgets"),
        "the brief went with the state word:\n{screen}"
    );
    // The head is said in the past for a child that will never open: `has no session yet` promises a
    // later, and this one has none. The fourth state, said in the right tense.
    assert!(
        screen.contains("never opened"),
        "the page still says `not yet` about a child that will never open:\n{screen}"
    );
    assert!(
        !screen.contains("has no session yet"),
        "the present-tense head is still drawn over a child that will never open:\n{screen}"
    );
}

/// `del` stops the child under the cursor by its session, and a finished one is not asked about.
/// The row names the model and the size of the child's context.
#[test]
fn del_stops_the_child_under_the_cursor_and_the_row_says_its_tokens() {
    let mut a = app();
    let mut child = brief("s-agent-toolu1", "look around", true);
    child.parent_session_id = Some("s".into());
    child.context_tokens = Some(13_647);
    a.apply(hello(
        "s",
        vec![brief("s", "parent", false), child],
        Hub::new("s").snapshot(),
    ));
    let say = |state: &str| {
        ServerFrame::Event(env(
            1,
            SessionEvent::Subagent {
                subagent_id: "s-agent-toolu1".into(),
                state: state.into(),
                prompt: "Bash ls".into(),
                role: "general-purpose".into(),
                task: "list the files".into(),
                model: "claude/haiku5.5".into(),
                answer: None,
                slug: "look-around".into(),
            },
        ))
    };
    a.apply(say("running"));
    a.key(Key::CtrlG);
    let screen = a.screen(140, 24).join("\n");
    assert!(
        screen.contains("Claude Code · haiku5.5 · 13k tokens"),
        "{screen}"
    );
    let Some(Action::Slash { line }) = a.key(Key::Delete) else {
        panic!("del asks the daemon to stop the child");
    };
    assert_eq!(line, "job kill s-agent-toolu1");

    a.apply(say("failed"));
    a.subagents_finished_open = true;
    assert!(a.key(Key::Delete).is_none(), "it has ended");
}
