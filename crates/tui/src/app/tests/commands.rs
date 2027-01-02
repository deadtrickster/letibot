//! Slash commands and the dispatcher.

use super::*;

/// The door's verbs are typed with hyphens: the hyphen form is what is OFFERED, the underscore
/// form is ACCEPTED, and the wire still carries the TOOL's own name - this is a textual transform
/// and not knowledge about the tool.
#[test]
fn a_door_verb_is_typed_with_hyphens() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(door_row("web_search", "query", "text"));

    // Offered hyphenated. Tab from `/web-` reaches it.
    typed(&mut a, "/web-");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/web-search");

    // And the underscore form is accepted rather than refused - an operator who
    // types what the daemon calls it should not be told they are wrong.
    assert_eq!(
        a.command("web-search blabla"),
        Some(Action::HeadRun {
            name: "web_search".into(),
            arguments: r#"{"query":"blabla"}"#.into(),
        }),
        "the hyphen form sends the TOOL's name"
    );
    assert_eq!(
        a.command("web_search blabla"),
        Some(Action::HeadRun {
            name: "web_search".into(),
            arguments: r#"{"query":"blabla"}"#.into(),
        }),
        "and so does the underscore form: `/web-search` and `/web_search` are one verb"
    );
    // Case is a hand's, not a meaning's.
    assert_eq!(
        a.command("Web-Search blabla"),
        Some(Action::HeadRun {
            name: "web_search".into(),
            arguments: r#"{"query":"blabla"}"#.into(),
        })
    );
}

/// The head holds no schema: the arguments come off the row. Four ways for the head to be right
/// without knowing what the tool is - the field the line goes into, the defaults that travel with
/// it, the no-bare-form refusal in the daemon's own words, and the JSON form for several arguments.
#[test]
fn the_bare_form_is_built_from_the_row_and_nothing_else() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(door_row("read", "path", "path"));
    assert_eq!(
        a.command("read crates/tui/src/app.rs"),
        Some(Action::HeadRun {
            name: "read".into(),
            arguments: r#"{"path":"crates/tui/src/app.rs"}"#.into(),
        })
    );

    // A default travels with the line, so a bare form sends what a model's minimal
    // call would have sent.
    let mut b = app();
    b.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    let mut row = door_row("web_fetch", "url", "url");
    if let ServerFrame::Settings { rows } = &mut row {
        rows[0].tools[0]
            .defaults
            .insert("format".into(), "markdown".into());
    }
    b.apply(row);
    // Compared as a VALUE, not as a string. Key order in a JSON object is not a fact
    // about the call, and an assertion on it would fail the day the map's iteration
    // changes while the call stayed the same.
    let Some(Action::HeadRun { name, arguments }) = b.command("web-fetch http://example.invalid")
    else {
        panic!("the bare form did not produce a door call");
    };
    assert_eq!(name, "web_fetch");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&arguments).expect("an object"),
        serde_json::json!({"url": "http://example.invalid", "format": "markdown"}),
        "the field the line went into, and the default that travelled with it"
    );

    // No bare form: the daemon's own sentence, not the head's guess. Called on the function rather
    // than through `command` because the door's three tools all have one required field today, so
    // this branch is reachable only by an allowlist entry with two - and it must still be tested.
    let mut c = app();
    c.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    let two_fields = letibot_sessionlog::HeadRunTool {
        name: "pair".into(),
        field: String::new(),
        kind: String::new(),
        defaults: Default::default(),
        why_json: "`pair` needs 2 fields (a, b)".into(),
    };
    let why = c
        .head_run_call(&two_fields, "a b")
        .expect_err("a tool with no bare form is refused");
    assert_eq!(
        why, "`pair` needs 2 fields (a, b)",
        "the daemon's own sentence"
    );
    // And a bare verb with nothing after it is refused by name, with the field named  -
    // a call to a tool that needs a query, with no query, is a call nobody meant.
    let read = letibot_sessionlog::HeadRunTool {
        name: "read".into(),
        field: "path".into(),
        kind: "path".into(),
        defaults: Default::default(),
        why_json: String::new(),
    };
    let why = c.head_run_call(&read, "   ").expect_err("no path, no call");
    assert!(
        why.contains("/read WHAT") && why.contains("`path`"),
        "{why}"
    );
    assert!(why.contains("path"), "the kind is named: {why}");

    // And the JSON form stays, which is what a tool with several arguments needs.
    let Some(Action::HeadRun { arguments, .. }) = a.command(r#"read {"path":"x","limit":3}"#)
    else {
        panic!("the JSON form was not accepted");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&arguments).expect("an object"),
        serde_json::json!({"path": "x", "limit": 3}),
        "the JSON form goes through untouched — checked for BEING json and nothing else"
    );
    // The JSON form is entered by the brace, and only by it. A line with spaces is
    // ONE bare argument, which is how a path with a space in it works; a line that opens
    // with `{` is the operator asking for the JSON form and is parsed as one.
    let Some(Action::HeadRun { arguments, .. }) = a.command("read x y") else {
        panic!("a line with spaces is one bare path");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&arguments).unwrap(),
        serde_json::json!({"path": "x y"})
    );
    assert_eq!(
        a.command("read {not json"),
        None,
        "an opening brace promises JSON; a malformed one is refused, not read as a path"
    );
    assert!(
        a.notice.as_deref().is_some_and(|n| n.contains("read")),
        "and the refusal names the verb: {:?}",
        a.notice
    );
    // And the object is passed through unexamined - checked for BEING json and nothing else: the
    // head does not know `path` is required, so it does not pretend to, and the tool's own refusal
    // is the one that reaches the operator.
    let Some(Action::HeadRun { arguments, .. }) = a.command(r#"read {"limit":3}"#) else {
        panic!("an object is accepted whatever is in it");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&arguments).unwrap(),
        serde_json::json!({"limit": 3})
    );
}

/// The door's list is the daemon's allowlist, not the row: a row naming a tool the daemon does not
/// admit is not a door verb, and a head that trusted a row over the list would be offering a call
/// the daemon refuses.
#[test]
fn a_row_naming_a_tool_outside_the_allowlist_is_not_a_door_verb() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(door_row("bash", "command", "text"));
    assert!(
        matches!(a.command("bash rm -rf /"), Some(Action::Slash { .. })),
        "the door does not admit `bash` and the row cannot make it"
    );
}

/// A verb the head has no tool for is not swallowed by the door. The door arm runs first in
/// `command`, so a name it does not match must fall through to everything else - otherwise every
/// verb in the registry would be refused by a door that never heard of it.
#[test]
fn a_verb_that_is_not_a_door_tool_falls_through() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(door_row("read", "path", "path"));
    // A daemon verb still goes to the daemon.
    assert!(matches!(
        a.command("gate recent"),
        Some(Action::Slash { .. })
    ));
    // And a head verb still does what it did.
    assert_eq!(a.command("t"), None);
    assert!(a.tools.is_open());
    // A door name with no row is not a door: nothing was published, so nothing is
    // matched, and it goes to the daemon like any other unknown word.
    assert!(matches!(
        a.command("web-search blabla"),
        Some(Action::Slash { .. })
    ));
}

/// The completion table and the dispatcher are not two lists kept in agreement by maintenance: a
/// `match` is not reflectable, so this reads the source of [`App::command`] and names every verb in
/// it, so an arm with no row in [`SLASH_COMMANDS`] fails here. Aliases are excluded on purpose.
#[test]
fn every_verb_the_dispatcher_acts_on_is_offered_by_tab() {
    // The dispatcher's own source, so this cannot drift from the code it is about.
    const SRC: &str = include_str!("../commands.rs");
    let start = SRC
        .find("fn command(&mut self, cmd: &str) -> Option<Action> {")
        .expect("the dispatcher");
    let mut depth = 0usize;
    let mut end = start;
    for (i, c) in SRC[start..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = start + i;
                    break;
                }
            }
            _ => {}
        }
    }
    let body = &SRC[start..end];

    // Plain string surgery, no regex: this crate has no regex dependency and
    // adding one to a test would be a dependency for the test's convenience.
    let mut acted: Vec<String> = Vec::new();
    let quoted = |hay: &str| -> Vec<String> {
        hay.split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    };
    // `verb_arg(cmd, "x")` - the leading-position verbs that take arguments.
    for (i, _) in body.match_indices("verb_arg(cmd, \"") {
        let rest = &body[i + "verb_arg(cmd, \"".len()..];
        if let Some(q) = rest.find('"') {
            acted.push(rest[..q].to_string());
        }
    }
    // `matches!(cmd, "a" | "b")`.
    for (i, _) in body.match_indices("matches!(cmd, ") {
        let rest = &body[i + "matches!(cmd, ".len()..];
        let close = rest.find(')').expect("a matches! has a close");
        acted.extend(quoted(&rest[..close]));
    }
    // `cmd.strip_prefix("switch ")`.
    for (i, _) in body.match_indices("cmd.strip_prefix(\"") {
        let rest = &body[i + "cmd.strip_prefix(\"".len()..];
        if let Some(q) = rest.find('"') {
            acted.push(rest[..q].trim().to_string());
        }
    }
    // The `match cmd` arms: a run of `"a" | "b"` before a `=>`, at the match's own depth. The
    // depth is the guard that matters - a string literal inside an arm's BODY also begins a trimmed
    // line with a quote, and grepping without it reports the prose in `self.say`.
    let mi = body.find("        match cmd {").expect("the match");
    let mut d = 0i32;
    for line in body[mi..].split('\n') {
        let t = line.trim();
        if d == 1 && t.starts_with('"') && t.contains("=>") {
            let head = t.split("=>").next().unwrap_or("");
            acted.extend(quoted(head));
        }
        d += line.matches('{').count() as i32 - line.matches('}').count() as i32;
    }
    assert!(
        acted.len() > 20,
        "the extraction found {} verbs",
        acted.len()
    );

    // Tab offers this head's verbs and the daemon's, so a verb the head ACTS ON is offered as
    // long as either list has it: `/fork` is the daemon's verb with a card in front of it, and the
    // daemon names it on the settings row (`App::daemon_verbs`).
    let mut hinted = app();
    hinted.apply(ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::DAEMON_VERBS_KEY.into(),
            // The daemon's own list, as it publishes it (`harnessd/src/slash.rs::VERBS`), which is
            // what `App::daemon_verbs` reads and what Tab therefore offers.
            value: "auto-compact,boundary,clear,default-model,effort,flowy,fork,gate,job,listen,login,mcp,models,monitor,nag,note,permissions,prune,queue,shadow,supervise,tools".into(),
            source: "default".into(),
            editable: String::new(),
            choices: Vec::new(),
            tools: Vec::new(),
        }],
    });
    let daemon = hinted.daemon_verbs();
    let mut offered: Vec<&str> = SLASH_COMMANDS.iter().map(|(n, _)| *n).collect();
    offered.extend(daemon.iter().map(String::as_str));
    let mut missing: Vec<&String> = acted
        .iter()
        .filter(|v| {
            !offered.contains(&v.as_str())
                    && !HEAD_COMMAND_ALIASES.contains(&v.as_str())
                    // A `reseat` modifier is the same verb: the table carries the base and
                    // the one modifier worth a line of its own.
                    && !v.starts_with("reseat")
        })
        .collect();
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "/help and Tab cannot offer a verb the head acts on: {missing:?}\n\
             Add a row to SLASH_COMMANDS (or to HEAD_COMMAND_ALIASES if it is a spelling of \
             another verb). This is the gap `slash-completion-2026-09-23.py` measured."
    );
}

#[test]
fn the_facts_and_the_keys_are_on_their_own_rows_not_in_the_field() {
    let mut a = app();
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    let screen = a.screen(100, 20);
    let (row, _) = a.cursor().unwrap();
    let joined = screen.join("\n");
    // The top edge closes the box and says nothing: the legend that lived
    // there - model, dialect, endpoint, verbosity - was a row of attention
    // the eye paid on every return to the field for facts read once.
    assert!(screen[row - 1].contains('╭'), "{:?}", screen[row - 1]);
    assert!(!screen[row - 1].contains("normal"), "{:?}", screen[row - 1]);
    // …the bottom edge closes the box and says nothing, because nothing has
    // gone wrong…
    assert!(screen[row + 1].contains('╰'), "{:?}", screen[row + 1]);
    assert!(
        !screen[row + 1].contains("seq"),
        "the telemetry is not resident in the operator's frame: {:?}",
        screen[row + 1]
    );
    // …and the keys on a bar below the box, never in the field.
    assert!(screen[row + 2].contains("ctrl-s"), "{:?}", screen[row + 2]);
    assert!(!screen[row].contains("ctrl-s"), "{:?}", screen[row]);
    assert!(!joined.contains("dropped 0"), "{joined}");
    // Reachable in one command, with the sequence numbers, the full id, and
    // the verbosity.
    a.command("status");
    let stats = a.screen(100, 40).join("\n");
    assert!(stats.contains("dropped"), "{stats}");
    assert!(stats.contains("seq"), "{stats}");
    assert!(stats.contains("verbosity"), "{stats}");
    assert!(stats.contains("normal"), "{stats}");
}

/// The completion table lists what this head implements: every verb in it is one this head
/// answers. A table naming a verb the head refuses is the allowlist defect with the sign flipped -
/// the head advertising something it does not have.
#[test]
fn every_listed_slash_command_is_one_this_head_answers() {
    for (name, _key) in SLASH_COMMANDS {
        // A stated contract, checked rather than assumed: the head documents itself with this table,
        // so an entry that does nothing is `/help` lying. "Something happened" is an action for the
        // driver or a line said into the notice - the composer is untouched either way.
        let mut a = app();
        a.session_id = "s1".into();
        // The observable for a pane toggle is the pane: `ctrl-p` and `/subagents` return `None` and
        // say nothing, because a screen appearing or disappearing is its own feedback. So "something
        // happened" is an action, a line said, or a pane changing state - checked by diffing flags.
        let panes = |a: &App| {
            (
                a.is_open(Surface::Help),
                a.is_open(Surface::Stats),
                a.is_open(Surface::Picker),
                a.is_open(Surface::Todos),
                a.is_open(Surface::Subagents),
                a.is_open(Surface::Jobs),
                a.is_open(Surface::Config),
                a.pick == Some(Pick::Mode),
                a.pick == Some(Pick::Model),
                // The card has two settings, so a verb that opens one
                // is a verb that did something - and this closure is where "something"
                // is defined for the self-documentation check.
                a.pick == Some(Pick::Verbosity),
                // And the repo card, which `/repo` and a click on the git field open - one
                // entry with the diff card's, both the head's own, because a tuple compares only
                // up to twelve.
                matches!(a.pick, Some(Pick::Diff | Pick::Repo)),
                a.slash_out.is_some(),
            )
        };
        let before = panes(&a);
        let action = a.submit(format!("/{name}"));
        assert!(
            action.is_some() || a.notice.is_some() || panes(&a) != before,
            "/{name} ({}) is listed and did nothing — no action, no notice, \
                 no pane changed",
            crate::i18n::t(_key)
        );
        assert_eq!(a.input(), "", "/{name} left the composer dirty");
        assert!(
            a.notice.is_none() || !a.notice.as_deref().unwrap_or("").contains("unknown"),
            "/{name} is listed and reported as unknown"
        );
    }
    // And the seven this commit added are really on it.
    for want in [
        "todos",
        "subagents",
        "peek",
        "resume",
        "promote",
        "models",
        "resync",
    ] {
        assert!(
            SLASH_COMMANDS.iter().any(|(n, _)| *n == want),
            "/{want} is missing from the completion table"
        );
    }
}

#[test]
fn a_path_is_shortened_at_a_separator_and_a_pattern_is_not() {
    assert_eq!(
        ellipsise_left("/home/dead/Projects/letibot/crates/tui", 22),
        "…/letibot/crates/tui",
        "whole segments, and the longest suffix that fits"
    );
    assert_eq!(
        shorten_subject("crates/tui/src/app.rs", 14),
        "…/src/app.rs",
        "a path loses its left"
    );
    assert_eq!(
        shorten_subject("^pub (fn|struct|enum)", 12),
        "^pub (fn|st…",
        "a pattern loses its right — it is read from the start"
    );
    assert_eq!(
        shorten_subject("**/*.{md,json,toml,yaml}", 12),
        "**/*.{md,js…",
        "and so does a glob, slash or no slash"
    );
    assert_eq!(
        shorten_subject("\"what is src/main.rs for\"", 12),
        "\"what is sr…",
        "a quoted sentence is prose with a slash in it, not a path"
    );
    // A single segment with no separator to cut on falls back to characters
    // rather than returning something wider than it was asked for.
    assert!(rano::width::text::width(&ellipsise_left("averylongsinglesegment", 10)) <= 10);
}

/// With a name after it the line goes over as typed - `--once` has to survive, and it is the
/// reason bare-vs-argument is the split. `--key` is the masked card's, never the line's.
#[test]
fn models_with_an_argument_still_goes_straight_to_the_daemon() {
    let mut a = app();
    a.session_id = "s1".into();
    for line in ["models deepseek/deepseek-flash", "models grok --once"] {
        match a.command(line) {
            Some(Action::Slash { line: sent }) => assert_eq!(sent, line),
            other => panic!("{line}: {other:?}"),
        }
        assert!(a.pick.is_none(), "{line} is not a menu");
    }
    assert_eq!(a.command("models grok --key xai-test"), None);
    assert!(
        a.key_ask.is_some(),
        "an inline key opens the masked card instead"
    );
}

/// The shell path leaves plain and `/` lines alone, and the slash path
/// leaves `!` lines alone - each completes only its own sigil, so a line
/// is never completed by the wrong one.
#[test]
fn the_shell_path_leaves_plain_and_slash_lines_alone_and_vice_versa() {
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
    // A plain prompt line is untouched by the shell path.
    typed(&mut a, "hello");
    a.key(Key::Tab);
    assert_eq!(a.input(), "hello", "a plain line is untouched");
    // A `/` line is untouched by the shell path (it is the slash path's).
    a.set_composer("/se");
    a.completion = None;
    a.key(Key::Tab);
    assert_eq!(a.input(), "/sessions", "a / line goes to the slash path");
    // A `!` line is untouched by the slash path.
    a.set_composer("! ls");
    a.completion = None;
    a.key(Key::Tab);
    assert_eq!(a.input(), "! ls -la", "a ! line goes to the shell path");
}

/// A slash reply is drawn as the kind the daemon typed it: `slash_listing` opens the pane however
/// short it is, and `slash` stays a note however long. `/job ID` can hand back 16 KiB of a
/// command's output, which must not land in the scrollback.
#[test]
fn a_slash_reply_renders_as_its_typed_row() {
    let mut a = App::new(plain_cfg(80));
    let notes_before = a.notes.len();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Warning {
            code: "slash_listing".into(),
            detail: "/tools\nread\nwrite".into(),

            compaction: None,
        },
    )));
    assert!(a.slash_out.is_some(), "a two-line listing is a listing");
    assert_eq!(a.notes.len(), notes_before, "and must not also be a note");
    let screen = a.screen(80, 24).join("\n");
    assert!(screen.contains("/tools"), "{screen}");
    assert!(screen.contains("write"), "{screen}");

    // Esc closes it and the conversation is back.
    a.key(Key::Esc);
    assert!(a.slash_out.is_none());

    // A note stays a note at any length: a screen for it would be a keystroke to dismiss nothing.
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Warning {
            code: "slash".into(),
            detail:
                "/mode automode\nthis session is at `automode`\nwrites allowed\nbash on\nrooms on"
                    .into(),

            compaction: None,
        },
    )));
    assert!(a.slash_out.is_none(), "a note is not a listing");
    assert!(a.notes.len() > notes_before);
}

/// A slash verb's echo rides the `Accepted` frame the daemon's reader thread writes, and its
/// answer rides a `Warning` event its pump thread writes: the two race on the one socket, so the
/// echo can arrive AFTER the answer it echoed. Past its own seq the echo is history, and it must
/// not take the answer's line down.
#[test]
fn a_late_slash_echo_does_not_overwrite_the_verbs_answer() {
    let hub = Hub::new("s");
    let mut a = app();
    a.clock(1_000);
    a.apply(hello("s", vec![brief("s", "one", false)], hub.snapshot()));
    // The daemon appends the acceptance at seq 1, then the verb's answer at seq 2.
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::CommandIssued {
            head_id: "h1".into(),
            identity: "dead".into(),
            command: "slash".into(),
            client_request_id: "r1".into(),
            note: "/remote-control status".into(),
        },
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::Warning {
            code: "slash".into(),
            detail: "/remote-control status\nremote-control: on — the head API lists this session \
                     and can drive it"
                .into(),
            compaction: None,
        },
    )));
    let answer = a.screen(120, 20).join("\n");
    assert!(
        answer.contains("the head API lists this session"),
        "{answer}"
    );
    // The acceptance frame of that same command, from the other daemon thread and late.
    a.apply(ServerFrame::Accepted {
        client_request_id: "r1".into(),
        seq: 1,
        note: "/remote-control status".into(),
    });
    let after = a.screen(120, 20).join("\n");
    assert!(
        after.contains("the head API lists this session"),
        "the late echo took the answer's line down:\n{after}"
    );
}

/// A subprocess's control bytes never reach the terminal: what `/job` returns is whatever the
/// command wrote - colour, cursor moves, a scroll region - and rendered straight those are
/// instructions to the operator's terminal from a process nobody vetted.
#[test]
fn a_slash_listing_strips_control_characters() {
    let mut a = App::new(plain_cfg(80));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::Warning {
            code: "slash_listing".into(),
            detail: "/job j1\n\u{1b}[2m dim \u{1b}[0m\nb\nc\nd".into(),

            compaction: None,
        },
    )));
    let (_, lines) = a.slash_out.clone().expect("a listing");
    assert!(
        !lines.iter().any(|l| l.contains('\u{1b}')),
        "an escape survived into the pane: {lines:?}"
    );
    assert!(
        lines[0].contains("dim"),
        "the text itself is kept: {lines:?}"
    );
}

#[test]
fn ctrl_q_and_slash_jobs_toggle_the_pane_and_esc_closes_it() {
    let mut a = App::new(plain_cfg(80));
    // Opening asks the daemon for its table; closing asks nothing.
    assert_eq!(a.key(Key::CtrlQ), Some(Action::ListJobs));
    assert!(a.is_open(Surface::Jobs));
    assert_eq!(a.key(Key::CtrlQ), None);
    assert!(!a.is_open(Surface::Jobs));

    assert_eq!(a.command("jobs"), Some(Action::ListJobs));
    assert!(a.is_open(Surface::Jobs));
    a.key(Key::Esc);
    assert!(
        !a.is_open(Surface::Jobs),
        "esc closes the pane like the other screens"
    );
}

/// A verb has to be the whole word: `strip_prefix("mode")` took `/models` as `/mode` with the
/// argument `ls` and returned before the fallthrough that forwards a daemon verb, so `/models`
/// never left the head.
#[test]
fn a_command_that_merely_starts_like_a_verb_is_not_that_verb() {
    assert_eq!(verb_arg("mode", "mode"), Some(""));
    assert_eq!(verb_arg("mode automode", "mode"), Some("automode"));
    assert_eq!(verb_arg("models", "mode"), None, "the reported one");
    assert_eq!(
        verb_arg("newton", "new"),
        None,
        "not a session called `ton`"
    );
    assert_eq!(verb_arg("renamed", "rename"), None);
    assert_eq!(verb_arg("cellsomething", "cells"), None);
}

/// The queue's person-verbs are typed, and they go over as typed. A bare `/queue` opens the pane;
/// every verb the daemon's own warnings name is a line the head does not know and does not need to -
/// the daemon parses it, scopes it to this session's repository and answers on the log.
#[test]
fn the_queue_verbs_a_person_types_go_to_the_daemon() {
    let mut a = app();
    a.session_id = "s1".into();
    for line in [
        "queue regate",
        "queue regate main",
        "queue restart s-1234",
        "queue approve s-1234",
        "queue rm s-1234",
        "queue veto s-1234 the tests do not build",
    ] {
        match a.command(line) {
            Some(Action::Slash { line: sent }) => assert_eq!(sent, line),
            other => panic!("`/{line}` did not reach the daemon: {other:?}"),
        }
    }
    // The bare word is still the pane, and not a line for the daemon.
    assert!(!matches!(a.command("queue"), Some(Action::Slash { .. })));
}

/// `/remote-control [on|off|status]` is the daemon's verb: the head keeps no list of the daemon's
/// verbs, so every form travels as typed and the daemon answers it, and the list the daemon
/// publishes is what Tab offers.
#[test]
fn remote_control_travels_to_the_daemon_and_is_offered() {
    let mut a = app();
    a.session_id = "s1".into();
    for line in [
        "remote-control",
        "remote-control on",
        "remote-control off",
        "remote-control status",
    ] {
        match a.command(line) {
            Some(Action::Slash { line: sent }) => assert_eq!(sent, line),
            other => panic!("`/{line}` did not reach the daemon: {other:?}"),
        }
    }
    assert!(
        a.notice.as_deref().is_none_or(|n| !n.contains("unknown")),
        "the head refused a verb it does not keep: {:?}",
        a.notice
    );

    // The daemon publishes its verbs (`harnessd/src/slash.rs::VERBS`); Tab offers this one from
    // that row, never from a head-side list.
    a.apply(ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::DAEMON_VERBS_KEY.into(),
            value: "remote-control,models".into(),
            source: "default".into(),
            editable: String::new(),
            choices: Vec::new(),
            tools: Vec::new(),
        }],
    });
    a.set_composer("/remote");
    a.key(Key::Tab);
    assert_eq!(a.input(), "/remote-control");
}

/// And the whole-word rule holds: `/models` is no longer swallowed by the
/// `mode` arm, which took it as `/mode` with the argument `ls`. Bare it opens
/// the picker; with a name it goes to the daemon.
#[test]
fn slash_models_reaches_the_daemon() {
    let mut a = app();
    a.session_id = "s1".into();
    assert_eq!(a.command("models"), Some(Action::Settings));
    assert!(a.pick == Some(Pick::Model), "bare /models is the menu");
    a.key(Key::Esc);
    match a.command("models deepseek") {
        Some(Action::Slash { line }) => assert_eq!(line, "models deepseek"),
        other => panic!("/models NAME must go to the daemon, got {other:?}"),
    }
    // While `/mode` still opens the picker, and `/mode NAME` still types it.
    assert!(matches!(a.command("mode"), Some(Action::Settings) | None));
    assert!(a.pick == Some(Pick::Mode) || a.settings.is_empty());
}

/// The same split for `/subagents`, a word the head owns as the subagent tree: bare it is the pane,
/// and a word after it is the daemon's cap verb - the line the config pane seeds with Enter, so the
/// number has a way in from the row that shows it.
#[test]
fn slash_subagents_reaches_the_daemon_with_a_number() {
    let mut a = app();
    a.session_id = "s1".into();
    assert_eq!(a.command("subagents"), None, "bare /subagents is the pane");
    assert!(a.is_open(Surface::Subagents), "and it opens it");
    for line in ["subagents 3", "subagents default"] {
        match a.command(line) {
            Some(Action::Slash { line: sent }) => assert_eq!(sent, line, "{line} goes as typed"),
            other => panic!("{line} must go to the daemon, got {other:?}"),
        }
    }
}

/// `/theme` is the setting's whole door: bare it lists every palette this build offers - the three
/// it ships, `auto`, and the reader's own files - with the one in force marked; with a name it sets
/// one and writes the ONE line of `head.toml` that keeps it, leaving every other line alone.
#[test]
fn the_theme_verb_lists_sets_and_refuses() {
    let dir = std::env::temp_dir().join(format!("lb-theme-verb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("themes")).unwrap();
    std::fs::write(
        dir.join("head.toml"),
        "# mine\ntheme = \"auto\"\ndiff = \"unified\"\ncolor.plain = \"bold\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("themes").join("mine.toml"), "info = \"fg:6\"\n").unwrap();
    let mut a = app();
    a.prefs_path = Some(dir.join("head.toml"));
    // As `load_prefs` would have left them: `auto`, and a terminal that said it is light - so
    // `auto` has an answer to resolve to.
    a.theme_pref = Some("auto".into());
    a.light_background = Some(true);

    assert_eq!(a.command("theme"), None);
    let (title, lines) = a.slash_out.clone().expect("bare /theme opens a listing");
    assert_eq!(title, "/theme");
    let text = lines.join("\n");
    for name in ["auto", "terminal", "dark", "light", "mine"] {
        assert!(text.contains(name), "`{name}` is not offered:\n{text}");
    }
    assert!(
        lines.iter().any(|l| l.trim_start().starts_with("▸ light")),
        "`auto` resolved to the light palette and nothing says so:\n{text}"
    );

    assert_eq!(a.command("theme dark"), None);
    let file = std::fs::read_to_string(dir.join("head.toml")).unwrap();
    assert!(file.contains("theme = \"dark\""), "{file}");
    assert_eq!(
        file.matches("theme =").count(),
        1,
        "one line, not two:\n{file}"
    );
    assert!(
        file.contains("# mine") && file.contains("diff = \"unified\""),
        "the setting's write touched another line:\n{file}"
    );
    assert_eq!(a.theme_pref.as_deref(), Some("dark"));
    // The theme is process-wide in rano (`ACTIVE` is a lock, not a thread-local, for a dependency
    // built without `cfg(test)`), so it goes back at once: a test running beside this one measures
    // the DEFAULT table's looks, and a `dark` palette on its thread would fail it for no reason.
    rano::theme::set_active(None);

    // A name nothing has is said, and nothing is written.
    assert_eq!(a.command("theme drak"), None);
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains("drak"), "{said}");
    assert!(
        said.contains("auto"),
        "the refusal names what exists: {said}"
    );
    assert!(
        std::fs::read_to_string(dir.join("head.toml"))
            .unwrap()
            .contains("theme = \"dark\"")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/restart` asks the driver to restart this folder's daemon, named by the folder the daemon serves,
/// and refuses before a daemon has said which folder that is.
#[test]
fn restart_names_the_folder_whose_daemon_restarts() {
    let mut a = app();
    a.wiring.workspace = String::new();
    assert_eq!(
        a.command("restart"),
        None,
        "no daemon has said its folder yet"
    );
    a.wiring.workspace = "/work/arangodb".into();
    assert_eq!(
        a.command("restart"),
        Some(Action::RestartDaemon {
            workspace: "/work/arangodb".into()
        })
    );
}

/// A `/restart` typed during a fold acts at once: the daemon abandons the fold before it
/// commits, and the head says the dropped fold will rerun on the next turn.
#[test]
fn restart_during_a_compaction_acts_now_and_says_it_was_dropped() {
    let mut a = app();
    a.wiring.workspace = "/work/arangodb".into();
    a.fold_begins("938065 of 999999 tokens resident — compacting now");
    assert!(a.compacting.is_some(), "the premise: a fold is drawing");
    assert_eq!(
        a.command("restart"),
        Some(Action::RestartDaemon {
            workspace: "/work/arangodb".into()
        }),
        "/restart must not wait behind the compaction"
    );
    assert!(
        a.compacting.is_none() && a.compacting_why.is_none(),
        "the dropped fold stops drawing"
    );
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("the compaction was dropped and will rerun on the next turn"),
        "the head says what happened to the fold: {said}"
    );
}
