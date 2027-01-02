//! The reflow gate: every surface the head draws, at every window the operator can hand it, and
//! the checks a frame must pass at each: no line past the edge, no wide character cut by a wrap, no
//! answer field below the fold, no status line pushing the composer off.
//!
//! A new surface adds a row to [`cases`]; a surface not in the table is checked by nobody.

use super::*;
use letibot_transcript::ToolEditExcerpt;

/// The windows. Five widths the head is read at day to day, then the two that break renderers:
/// a narrow one, where every wrap is at its worst and the gutter is given up, and a short one,
/// where the fit ladder gives up rows in order and the order is what is being checked.
pub(super) const SIZES: [(usize, usize); 7] = [
    (80, 24),
    (100, 30),
    (120, 40),
    (160, 48),
    (200, 60),
    (60, 20),
    (120, 12),
];

/// Words that must be on the glass, and the smallest window they must be on it in. A transient
/// the fit ladder gives up below a certain width, or a row the vertical scroll carries away below
/// a certain height, is not a defect - so a needle says where it is owed rather than being dropped
/// for the sizes where it is not owed.
#[derive(Debug, Clone)]
pub(super) struct Needle {
    pub text: String,
    pub w: usize,
    pub h: usize,
}

/// How the surface takes its answer, and so what its frame owes the reader about it. A decision
/// card answers in its own box; a secret ask answers in the composer, which the tail rule already
/// keeps on the frame - what that surface additionally owes the reader is the row that says so.
#[derive(Default, PartialEq, Debug, Clone, Copy)]
pub(super) enum Answer {
    #[default]
    None,
    /// A titled reply box: `╭ reply ╮`, `╭ words ╮`, `╭ reason ╮`.
    Box,
    /// The composer, whole, is the answer field: the secret ask.
    Composer,
}

/// What a surface's frame must hold at every size.
#[derive(Default)]
pub(super) struct Expect {
    /// Words that must be on the glass: the newest line of the conversation, the pane's header,
    /// the composer's line under the caret.
    pub visible: Vec<Needle>,
    /// Long strings that must be drawn whole or cut with an ellipsis — never a word sawn off at
    /// the edge with nothing to say the rest exists.
    pub whole_or_ellipsis: Vec<String>,
    pub answer: Answer,
}

impl Expect {
    /// On the glass at every size.
    fn vis(mut self, s: &str) -> Self {
        self.visible.push(Needle {
            text: s.to_string(),
            w: 0,
            h: 0,
        });
        self
    }
    /// On the glass from `w` columns and `h` rows up: what the ladder gives up first, or what the
    /// vertical scroll carries off a short screen, is owed only where it fits.
    fn vis_from(mut self, s: &str, w: usize, h: usize) -> Self {
        self.visible.push(Needle {
            text: s.to_string(),
            w,
            h,
        });
        self
    }
    fn cut(mut self, s: &str) -> Self {
        self.whole_or_ellipsis.push(s.to_string());
        self
    }
    fn card(mut self) -> Self {
        self.answer = Answer::Box;
        self
    }
    /// The surface whose answer is typed into the composer: the secret ask.
    fn composer_answer(mut self) -> Self {
        self.answer = Answer::Composer;
        self
    }
}

/// One surface: a name (the contact sheet's directory) and the head's state with what its frame
/// owes the reader.
pub(super) struct Case {
    pub name: &'static str,
    pub build: fn() -> (App, Expect),
}

/// Every surface the gate draws. Order is the order the sheets are written in.
pub(super) fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "transcript",
            build: transcript,
        },
        Case {
            name: "tools-collapsed",
            build: tools_collapsed,
        },
        Case {
            name: "tools-expanded",
            build: tools_expanded,
        },
        Case {
            name: "subagents",
            build: subagents,
        },
        Case {
            name: "card-one",
            build: card_one,
        },
        Case {
            name: "card-dock-three",
            build: card_dock_three,
        },
        Case {
            name: "card-twelve-options",
            build: card_twelve_options,
        },
        Case {
            name: "card-secret",
            build: card_secret,
        },
        Case {
            name: "notices",
            build: notices,
        },
        Case {
            name: "status-marks",
            build: status_marks,
        },
        Case {
            name: "composer-draft",
            build: composer_draft,
        },
        Case {
            name: "sessions-picker",
            build: sessions_picker,
        },
        Case {
            name: "todos",
            build: todos,
        },
        Case {
            name: "jobs",
            build: jobs,
        },
        Case {
            name: "unicode",
            build: unicode_lines,
        },
        Case {
            name: "narrow-wrap",
            build: narrow_wrap,
        },
        Case {
            name: "rooms",
            build: rooms,
        },
        Case {
            name: "rooms-refs",
            build: rooms_refs,
        },
        Case {
            name: "rooms-ref-pane",
            build: rooms_ref_pane,
        },
    ]
}

// ─────────────────────────────── the content ───────────────────────────────

/// Prose with the inline marks the markdown engine has to keep across a wrap.
const PROSE: &str = "The reflow gate draws **every surface** at seven window sizes and checks \
the frame, not the source. An inline `crates/tui/src/app/tests/reflow.rs` path and a *long \
sentence that has to stay in one register even though it wraps onto three rows at eighty \
columns* sit in the same paragraph, because a style that bleeds past the wrap is the defect \
this fixture exists to catch.";

/// The block structures: a heading, a list, a nested list, and a numbered list.
const MARKDOWN: &str = "## What the gate checks\n\n- no line runs past the right edge\n\
- no two widgets are drawn in the same cells\n- a wide character is never cut in half\n\
  - a nested bullet, because the indent is where the wrap goes wrong\n\
  - another nested bullet with enough words in it that it has to wrap at eighty columns\n\n\
1. first step\n2. second step\n";

/// A fence: the code role, and one line long enough to be cut at every size.
const CODE: &str = "```rust\npub fn reflow(cfg: &RenderConfig, rows: &[String]) -> Vec<String> { \
   let inner = cfg.width.saturating_sub(gutter * 2).max(1);\n    rows.iter().map(|r| trim_to(r, \
inner)).collect()\n}\n```";

/// A Cyrillic line: the same alphabet the head's Russian catalog draws, with the punctuation the
/// wrap has to break after.
const CYRILLIC: &str = "Проверка переноса строк в терминале: длинное предложение, которое должно \
переноситься по словам, а не по байтам — 12345 · «кавычки» · ё.";

/// A CJK line and emoji, including a ZWJ family and a variation selector: the graphemes a
/// byte-oriented wrap cuts in half.
const CJK: &str = "终端重排测试：这是一段中文，需要在任意宽度下按字换行。Emoji: 🧪🚀 👨‍👩‍👧‍👦 \
❤️ ✅ — the last two are one grapheme each.";

/// One long path and one long URL: the narrowest wrap's worst case, and the two things that must
/// not be sawn off without an ellipsis.
const LONG_PATH: &str = "/home/dead/Projects/letibot/crates/tui/src/app/tests/reflow.rs";
const LONG_URL: &str = "https://example.com/some/extremely/long/path/that/keeps/going?with=query\
&more=params&and=another_one#the-fragment";

/// A tool payload that is ONE line: there is no wrap point in it, so the only honest drawing is a
/// cut with an ellipsis.
const ONE_LONG_LINE: &str = "RESULT \
012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789\
012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789\
012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789";

/// The newest line of the conversation on the surfaces that end with an assistant row. The gate
/// reads it off the frame: a reader at the bottom of the scroll must see what the model just said.
const NEWEST: &str = "the newest line: it must be on the glass at 12 rows and at 200 columns";

// ─────────────────────────────── the builders ───────────────────────────────

/// A head with a session, so the header has something to name.
fn seeded() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "reflow gate", false)],
        Hub::new("s").snapshot(),
    ));
    a
}

/// Rows appended in order, with the sequence numbers kept straight.
struct Feed {
    a: App,
    seq: u64,
}

impl Feed {
    fn new(a: App) -> Self {
        Feed { a, seq: 10 }
    }

    /// Announce a row and give it its body, the way the daemon's append reaches a head.
    fn row(&mut self, id: &str, kind: &str, item: TranscriptItem) {
        shell_row(&mut self.a, self.seq, id, kind, item);
        self.seq += 2;
    }

    fn user(&mut self, id: &str, text: &str) {
        self.row(id, "user", operator_row(text));
    }

    fn assistant(&mut self, id: &str, text: &str) {
        self.row(
            id,
            "assistant",
            TranscriptItem::Assistant {
                text: text.to_string(),
                tool_calls: Vec::new(),
                truncated: false,
            },
        );
    }

    fn tool(&mut self, id: &str, name: &str, payload: &str, edits: Vec<ToolEditExcerpt>) {
        self.row(
            id,
            "tool_result",
            TranscriptItem::ToolResult {
                call_id: format!("{id}c"),
                name: name.into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: payload.into(),
                edits,
                origin: None,
                media: None,
                blobs: Vec::new(),
                ran_ms: None,
                decision: None,
            },
        );
    }

    /// The last thing the model said.
    fn newest(&mut self) {
        self.assistant("newest", NEWEST);
    }
}

/// A small edit's two sides, so a diff has real content to lay out.
fn diff_edit(path: &str) -> ToolEditExcerpt {
    ToolEditExcerpt {
        path: path.into(),
        created: false,
        before_start: 12,
        after_start: 12,
        before_lines: 3,
        after_lines: 4,
        truncated: false,
        before: "fn gutter(w: usize) -> usize {\n    if w >= 40 { Self::GUTTER } else { 0 }\n}\n"
            .into(),
        after: "fn gutter(w: usize) -> usize {\n    // The gutter is the first thing given up.\n \
                if w >= 40 { Self::GUTTER } else { 0 }\n}\n"
            .into(),
        note: String::new(),
    }
}

/// The conversation: prose, markdown blocks and a fence, ending on the newest line.
fn transcript() -> (App, Expect) {
    let mut f = Feed::new(seeded());
    f.user(
        "u1",
        "draw every surface at seven sizes and tell me what breaks",
    );
    f.assistant("a1", PROSE);
    f.assistant("a2", MARKDOWN);
    f.assistant("a3", CODE);
    f.newest();
    let a = f.a;
    (
        a,
        Expect::default()
            .vis(NEWEST)
            // The first sentence as it is drawn: the renderer consumes the `**` markers, so a
            // needle that keeps them matches nothing on the glass.
            .cut("The reflow gate draws every surface at seven window sizes and checks the frame"),
    )
}

/// Tool rows collapsed: the header line only. `bash`, `read`, an `edit` with a diff, and a
/// payload that is one long line.
fn tool_rows(f: &mut Feed) {
    f.tool(
        "tb",
        "bash",
        "total 124\ndrwxrwxr-x 22 dead dead  4096 Oct  6 09:46 .\n-rw-rw-r-- 1 dead dead 12345 Dec 23 20:22 reflow.rs\n",
        Vec::new(),
    );
    f.tool(
        "tr",
        "read",
        "1| pub(crate) fn gutter(w: usize) -> usize {\n2|     if w >= 40 { Self::GUTTER } else { 0 }\n3| }\n",
        Vec::new(),
    );
    f.tool(
        "te",
        "edit",
        "edited crates/tui/src/ui/screen.rs",
        vec![diff_edit("crates/tui/src/ui/screen.rs")],
    );
    f.tool("tl", "bash", ONE_LONG_LINE, Vec::new());
}

fn tools_collapsed() -> (App, Expect) {
    let mut f = Feed::new(seeded());
    tool_rows(&mut f);
    f.newest();
    (
        f.a,
        Expect::default()
            .vis(NEWEST)
            .cut("drwxrwxr-x 22 dead dead  4096 Oct  6 09:46"),
    )
}

/// The same rows with the one-line payload's window open: the widest content the head can be
/// asked to draw is an opened payload, and it is the one that has to give.
fn tools_expanded() -> (App, Expect) {
    let mut f = Feed::new(seeded());
    tool_rows(&mut f);
    f.a.open_payload_window("tl".into());
    (f.a, Expect::default().cut(ONE_LONG_LINE))
}

/// The subagent tree: a running child, a parked one, a finished one with an answer, and the pane
/// open over the conversation.
fn subagents() -> (App, Expect) {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    for (n, (id, state, answer)) in [
        ("s-sub-1", "running", None),
        ("s-sub-2", "queued", None),
        (
            "s-sub-3",
            "finished",
            Some("the reader's off-by-one is in the wrap, not the width"),
        ),
    ]
    .iter()
    .enumerate()
    {
        a.apply(ServerFrame::Event(env(
            20 + n as u64,
            SessionEvent::Subagent {
                subagent_id: (*id).into(),
                state: (*state).into(),
                prompt: format!(
                    "find the off-by-one in the {n}th wrap and fix it without touching the width math"
                ),
                role: "coder".into(),
                task: String::new(),
                model: "qwen-3.8-flash-next".into(),
                answer: answer.map(str::to_string),
                slug: format!("wrap-fix-{n}"),
            },
        )));
    }
    a.key(Key::CtrlG);
    (
        a,
        Expect::default()
            .vis("wrap-fix-0")
            .cut("find the off-by-one in the 0th wrap"),
    )
}

/// A decision card of its usual shape: a summary, a detail, a ladder and the reply box.
fn card_one() -> (App, Expect) {
    let mut a = seeded();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::DecisionRequested {
            req_id: "d1".into(),
            kind: "permission".into(),
            call_id: None,
            access: "write".into(),
            summary: "edit crates/tui/src/ui/screen.rs to keep the gutter".into(),
            target: "crates/tui/src/ui/screen.rs".into(),
            write_targets: Vec::new(),
            edits: Vec::new(),
            detail: "the frame trims every row to the inner width, then prefixes the gutter, so \
                     a row that was already at the inner width lands one gutter past the right \
                     edge of the terminal."
                .into(),
            options: decision_with(&[
                letibot_sessionlog::event::OptionKind::AllowOnce,
                letibot_sessionlog::event::OptionKind::AllowSession,
                letibot_sessionlog::event::OptionKind::RejectOnce,
            ])
            .options,
            options_note: String::new(),
            choices: Vec::new(),
            because: String::new(),
            advice: None,
            subagent: None,
            shadow: None,
            deadline: None,
            on_timeout: letibot_sessionlog::event::OnTimeout::Deny,
        },
    )));
    (
        a,
        Expect::default()
            .card()
            .cut("edit crates/tui/src/ui/screen.rs to keep the gutter"),
    )
}

/// Three cards open at once: only one is drawn, and the reader must be able to tell there are
/// more and how many.
fn card_dock_three() -> (App, Expect) {
    let mut a = seeded();
    for (n, kind) in ["permission", "permission", "question"].iter().enumerate() {
        let options = decision_with(&[
            letibot_sessionlog::event::OptionKind::AllowOnce,
            letibot_sessionlog::event::OptionKind::RejectOnce,
        ])
        .options;
        a.apply(ServerFrame::Event(env(
            1 + n as u64,
            SessionEvent::DecisionRequested {
                req_id: format!("d{n}"),
                kind: (*kind).into(),
                call_id: None,
                access: String::new(),
                summary: format!("the {n}nd question of three that are open at once"),
                target: String::new(),
                write_targets: Vec::new(),
                edits: Vec::new(),
                detail: format!("detail of card {n}, which is the one that gets the room"),
                options,
                options_note: String::new(),
                choices: if *kind == "question" {
                    vec!["yes".into(), "no".into(), "not now".into()]
                } else {
                    Vec::new()
                },
                because: String::new(),
                advice: None,
                subagent: None,
                shadow: None,
                deadline: None,
                on_timeout: letibot_sessionlog::event::OnTimeout::Deny,
            },
        )));
    }
    (a, Expect::default().card())
}

/// A question card with twelve choices: the ladder is longer than a short screen, so the gate
/// reads whether the answer field survives and whether the count of what fell off is said.
fn card_twelve_options() -> (App, Expect) {
    let mut a = seeded();
    let choices: Vec<String> = (1..=12)
        .map(|n| format!("choice {n}: a label long enough that it wraps at sixty columns"))
        .collect();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::DecisionRequested {
            req_id: "dq".into(),
            kind: "question".into(),
            call_id: None,
            access: String::new(),
            summary: "which of the twelve viewports should the sheet be built at?".into(),
            target: String::new(),
            write_targets: Vec::new(),
            edits: Vec::new(),
            detail: String::new(),
            options: Vec::new(),
            options_note: String::new(),
            choices,
            because: String::new(),
            advice: None,
            subagent: None,
            shadow: None,
            deadline: None,
            on_timeout: letibot_sessionlog::event::OnTimeout::Deny,
        },
    )));
    (
        a,
        Expect::default()
            .card()
            .cut("which of the twelve viewports should the sheet be built at?"),
    )
}

/// The password card: the one card that owns every key, drawn from its own slot.
fn card_secret() -> (App, Expect) {
    let mut a = seeded();
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::SecretRequested {
            req_id: "secret-s".into(),
            prompt: "[sudo] password for dead: ".into(),
            command: "sudo systemctl restart letibot-daemon".into(),
            deadline: 120_000,
            for_what: "the daemon's restart, which needs the box's password".into(),
            key: None,
            keep_ms: None,
            host: "lab2x1".into(),
            waiting: 1,
        },
    )));
    (
        a,
        Expect::default()
            // Not `card()`: a secret ask has no reply box of its own, because the password is typed
            // into the composer - and the composer's box is the answer field.
            .composer_answer()
            // The card's own keys row. Not owed at twelve rows: the card's window there is five rows
            // with a seam, and the row is below it - the frame keeps the answer field's box instead,
            // which is the row that matters more. The hint bar's "type the password" is not owed at
            // all: the ladder gives the hint up first.
            .vis_from("enter sends it", 0, 13)
            .vis("password")
            .cut("sudo systemctl restart letibot-daemon"),
    )
}

/// Notices: a warning and a failure, plus the transient the status row carries.
fn notices() -> (App, Expect) {
    let mut a = seeded();
    for (n, (code, detail)) in [
        (
            "slash_refused",
            "unknown command `/reflo` — /help lists them, and the one you meant is /reflow",
        ),
        (
            "transcript_store",
            "row 41's head is not the one that was stored: the store is 12 rows ahead of the \
             daemon's ledger and this head keeps reading",
        ),
    ]
    .iter()
    .enumerate()
    {
        a.apply(ServerFrame::Event(env(
            1 + n as u64,
            SessionEvent::Warning {
                code: (*code).into(),
                detail: (*detail).into(),
                compaction: None,
            },
        )));
    }
    a.say("the notice the head says out loud: nothing was sent, and why");
    a.screen(120, 30);
    (
        a,
        Expect::default()
            // The notice is middle-elided on a narrow row: the head of it and the `click for
            // details` tail survive at sixty columns, the middle does not.
            .vis_from("nothing was sent", 80, 0)
            .cut("row 41's head is not the one that was stored"),
    )
}

/// The status line with every mark it can carry at once: model, mode, the priority pin, the
/// context, remote-control and the queue's standings.
fn status_marks() -> (App, Expect) {
    let mut a = seeded();
    // ONE settings frame. A `Settings` frame replaces the whole list rather than adding to it, so
    // three frames would leave the head holding only the last one's rows - which is what the first
    // run of this gate mistook for a status line that dropped its marks.
    let row = |key: &str, value: &str| letibot_sessionlog::protocol::SettingRow {
        key: key.into(),
        value: value.into(),
        source: String::new(),
        editable: String::new(),
        choices: Vec::new(),
        tools: Vec::new(),
    };
    a.apply(ServerFrame::Settings {
        rows: vec![
            row("model", "qwen-3.8-flash-next"),
            row("mode", "automode"),
            row(letibot_sessionlog::protocol::REMOTE_CONTROL_KEY, "on"),
            row(letibot_sessionlog::protocol::PRIORITY_KEY, "background"),
        ],
    });
    // The context, from a finished turn's usage.
    a.apply(ServerFrame::Event(env(
        2,
        finished_costing("t1", Some(1_234_000)),
    )));
    // The queue's standings on the box's bottom edge, with a red gate step.
    a.apply(queue_frame(queues(
        vec![queue_review_row("r1", "red")],
        vec![queue_merge_row("m-1", "landing")],
    )));
    a.apply(ServerFrame::Event(env(3, testing::turn_started("t2"))));
    (
        a,
        Expect::default()
            // The transients are given up in order as the row narrows, so each is owed only from
            // the width where the row still has room for it. The model is not a needle at all:
            // while a turn runs the header names the model *answering*, not the configured one.
            .vis_from("remote-control on", 80, 0)
            .vis_from("priority background", 100, 0)
            .vis("ctx"),
    )
}

/// The composer with a long multi-line draft: the box grows, and the conversation above it shrinks.
fn composer_draft() -> (App, Expect) {
    let mut a = seeded();
    let draft = "the reflow gate must keep this draft readable: line one is already longer \
than a narrow window, line two is the same again, and line three is the one that has to stay \
reachable when the box runs out of room";
    a.key(Key::Paste(draft.replace('\n', " ")));
    // Three lines, typed the way a person makes them.
    for _ in 0..3 {
        a.key(Key::SoftEnter);
        a.key(Key::Paste(
            "a second line of the draft, long enough to wrap at sixty columns".into(),
        ));
    }
    // The line under the caret is the one the composer owes the reader, and the caret is at the
    // end of this draft: at a short window the box windows to the tail, and line one going
    // off the top is the scroll doing its job.
    let e = Expect::default()
        .cut(draft)
        .vis("a second line of the draft");
    (a, e)
}

/// The sessions picker (ctrl-s) over a list with long titles and a family.
fn sessions_picker() -> (App, Expect) {
    let mut a = app();
    let mut sessions = a_family();
    sessions.push(brief(
        "s-long",
        "a session whose title is long enough to be cut at every width the gate draws",
        true,
    ));
    a.apply(hello("s", sessions, Hub::new("s").snapshot()));
    a.key(Key::CtrlS);
    (
        a,
        Expect::default()
            .vis("parent")
            .cut("a session whose title is long enough to be cut"),
    )
}

/// The todos pane (ctrl-t): rows in every status, one with a body, one waiting on the operator.
fn todos() -> (App, Expect) {
    use letibot_sessionlog::event::{TodoBy, TodoEntry, TodoStatus};
    let mut a = seeded();
    let row = |content: &str, status, by| TodoEntry {
        content: content.into(),
        status,
        by,
        when: None,
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    };
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TodosUpdated {
            todos: vec![
                row(
                    "build the reflow gate for every surface at seven sizes",
                    TodoStatus::InProgress,
                    TodoBy::Model,
                ),
                row(
                    "a row with a body long enough to wrap: the pane folds it, and the fold must \
                     not cut a word without an ellipsis",
                    TodoStatus::Pending,
                    TodoBy::Model,
                ),
                row(
                    "write the contact sheets and look at them",
                    TodoStatus::Completed,
                    TodoBy::Operator,
                ),
                row(
                    "a row the operator set aside, which still has to draw its own mark",
                    TodoStatus::Postponed,
                    TodoBy::Operator,
                ),
            ],
        },
    )));
    a.key(Key::CtrlT);
    (
        a,
        Expect::default()
            .vis("build the reflow gate")
            .cut("a row with a body long enough to wrap"),
    )
}

/// The jobs pane (ctrl-q): running, exited, a named job and a long command.
fn jobs() -> (App, Expect) {
    let mut a = seeded();
    a.apply(jobs_frame(
        "s",
        vec![
            named_job(
                "j1",
                "release-build",
                "cargo build --release --workspace",
                true,
            ),
            daemon_job("j2", "until [ -f /tmp/done ]; do sleep 20; done", true),
            daemon_job(
                "j3",
                "ssh lab2x1 'cd ~/Projects/letibot && scripts/gate-at.sh . main HEAD~3'",
                false,
            ),
        ],
    ));
    a.key(Key::CtrlQ);
    (
        a,
        Expect::default()
            // The command, not the slug: `JobEntry::slug` is on the wire and is not drawn (see
            // `ui::panes::jobs`), so a slug on the glass would be a different feature.
            .vis("cargo build --release --workspace")
            .cut("scripts/gate-at.sh . main HEAD~3"),
    )
}

/// The two alphabets and the emoji, in the conversation, where the wrap is the head's own.
fn unicode_lines() -> (App, Expect) {
    let mut f = Feed::new(seeded());
    f.user("u1", CYRILLIC);
    f.assistant("a1", CJK);
    f.assistant(
        "a2",
        &format!("A path and a URL in one line: {LONG_PATH} and {LONG_URL}"),
    );
    f.newest();
    (
        f.a,
        Expect::default()
            // The CJK row is above the fold on a 12-row screen: a vertical fact, owed from the
            // height where the window reaches it.
            .vis_from("终端重排测试", 0, 20)
            .vis(NEWEST)
            .cut(LONG_PATH)
            .cut(LONG_URL),
    )
}

/// The narrowest wrap: one long path, one long URL, and the one-line payload, with no wrap point
/// between them at sixty columns.
fn narrow_wrap() -> (App, Expect) {
    let mut f = Feed::new(seeded());
    f.assistant("a1", &format!("see {LONG_PATH}"));
    f.assistant("a2", &format!("see {LONG_URL}"));
    f.tool("tl", "bash", ONE_LONG_LINE, Vec::new());
    f.newest();
    (
        f.a,
        Expect::default()
            .vis(NEWEST)
            .cut(LONG_PATH)
            .cut(LONG_URL)
            .cut(ONE_LONG_LINE),
    )
}

/// The pinned line's own words: long enough that the strip has to cut them at sixty columns.
const PINNED_LINE: &str =
    "the gate is green on lab2x1 and the queue is clear, so the branch lands tonight";

/// The room view: the channel list, two lines of talk, a pin on each and a reaction on the
/// newest. The strip over the chat folds to one line on the short pane, and the marks ride the
/// lines themselves, so both shapes are on the sheet.
fn rooms() -> (App, Expect) {
    let mut a = super::rooms::opened(1_000);
    super::rooms::reply(&mut a, super::rooms::rooms_reply(&[("host", 2, 2, 0)]));
    super::rooms::reply(
        &mut a,
        serde_json::json!({"type": "roster", "room": "host", "rows": [
            {"name": "s-a", "kind": "session", "connected": true, "project": "", "label": "s-a"},
            {"name": "s-b", "kind": "session", "connected": true, "project": "", "label": "s-b"}
        ]}),
    );
    super::rooms::reply(
        &mut a,
        super::rooms::history(
            "host",
            vec![
                super::rooms::msg(1, "host", "s-a", "session", PINNED_LINE),
                super::rooms::msg(2, "host", "s-b", "session", "ship it"),
            ],
        ),
    );
    super::rooms::reply(
        &mut a,
        serde_json::json!({"type": "marks", "room": "host", "rows": [
            {"seq": 1, "pinned": {"by": "operator", "ms": 2_000, "author": "s-a",
                                  "ts": 1_793_735_794_000u64, "text": PINNED_LINE}},
            {"seq": 2, "pinned": {"by": "operator", "ms": 3_000, "author": "s-b",
                                  "ts": 1_793_735_854_000u64, "text": "ship it"},
                          "reactions": {"+1": ["operator", "s-a"], "lgtm": ["s-b"]}}
        ]}),
    );
    (
        a,
        Expect::default()
            // The newest pin is the one line the strip keeps when it folds.
            .vis("ship it")
            // The older pin has a row of its own only where the pane is tall enough to give it one.
            .vis_from("#1 s-a:", 0, 24)
            .cut(PINNED_LINE),
    )
}

/// Local and remote refs ride on a wrapping room body at every size, without changing the pin case.
fn rooms_refs() -> (App, Expect) {
    let mut a = super::rooms::opened(1_000);
    a.wiring.workspace = "/w".into();
    a.set_features(rano::term::Features::ALL);
    super::rooms::reply(&mut a, super::rooms::rooms_reply(&[("host", 2, 41, 0)]));
    super::rooms::reply(
        &mut a,
        super::rooms::history(
            "host",
            vec![super::rooms::msg(
                41,
                "host",
                "s-b",
                "session",
                "the newest ref asks #40 and lab1x1#404, then keeps wrapping so both link shapes \
                 meet the narrow pane",
            )],
        ),
    );
    (a, Expect::default().vis("newest ref"))
}

/// The thread pane a `#<seq>` opens, at every window: the one room surface whose rows carry four
/// things at once - a seq, a clock, an author and a body - and the one the reader asked for, so what
/// it gives up at sixty columns is a choice rather than an accident of the scroll.
fn rooms_ref_pane() -> (App, Expect) {
    let (mut a, _) = rooms_refs();
    a.open_link("room:#40");
    let root = super::rooms::msg(
        38,
        "host",
        "s-b",
        "session",
        "when does the migration land?",
    );
    let line = super::rooms::msg(40, "host", "s-a", "session", "the migration is done");
    super::rooms::reply_as(
        &mut a,
        "ref:40",
        serde_json::json!({
            "type": "resolved_ref",
            "host": "lab2x1",
            "message": line,
            "root": 38,
            "thread": [root, line],
        }),
    );
    (
        a,
        Expect::default()
            .vis_from("the migration is done", 80, 24)
            .vis_from("thread #38, oldest first", 80, 24),
    )
}

// ─────────────────────────────── the checks ───────────────────────────────

/// A row's text with every escape this head wrote taken off it, so the checks read what a person
/// reads and not the rendition.
pub(super) fn plain_of(rows: &[String]) -> Vec<String> {
    rows.iter().map(|r| seen(r)).collect()
}

/// A row, shortened enough to live in an assertion message without swallowing it.
fn clip(s: &str) -> String {
    let t: String = s.chars().take(90).collect();
    if t.chars().count() < s.chars().count() {
        format!("{t}…")
    } else {
        t
    }
}

/// A grapheme cut in half by a wrap leaves an orphan behind: a combining mark, a variation
/// selector or a ZWJ at the start of a row (the tail of the grapheme the row above should have
/// kept) or at the end of one (the head of the grapheme the next row got). Both are the same
/// defect seen from either side, and both are drawn as a box or as a stray diacritic.
fn split_grapheme(row: &str) -> Option<&'static str> {
    let orphan = |c: char| {
        matches!(c as u32,
            0x0300..=0x036F   // combining diacritical marks
            | 0x1AB0..=0x1AFF // combining marks used in extended scripts
            | 0x20D0..=0x20FF // combining marks for symbols
            | 0xFE00..=0xFE0F // variation selectors
            | 0xE0100..=0xE01EF // variation selectors supplement
        ) || c == '\u{200D}' // ZWJ: the join in a family or a flag sequence
    };
    let trimmed = row.trim_end_matches([' ', '\t']);
    let first = trimmed.chars().next()?;
    if orphan(first) {
        return Some("the row opens with an orphaned combining mark or ZWJ");
    }
    if orphan(trimmed.chars().last()?) {
        return Some("the row ends with an orphaned combining mark or ZWJ");
    }
    None
}

/// Every place a needle's first six columns appear, in the order a reader meets them. Six is long
/// enough that a coincidence on the glass is unlikely and short enough to survive a cut.
fn starts_of(plain: &[String], needle: &str) -> Vec<(usize, usize)> {
    let head: Vec<char> = needle.chars().take(6).collect();
    let mut out = Vec::new();
    if head.len() < 4 {
        // A needle too short to probe: every row that holds it at all is a candidate, and the
        // trace walks it from where it sits.
        return plain
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                let at = r
                    .char_indices()
                    .find(|(n, _)| r[*n..].starts_with(needle))
                    .map(|(n, _)| r[..n].chars().count())?;
                Some((i, at))
            })
            .collect();
    }
    for (i, row) in plain.iter().enumerate() {
        let cs: Vec<char> = row.chars().collect();
        if cs.len() < head.len() {
            continue;
        }
        for s in 0..=cs.len() - head.len() {
            if cs[s..s + head.len()] == head[..] {
                out.push((i, s));
            }
        }
    }
    out
}

/// Where a wrap leaves the needle on the next row, as `(column, chars of the rest skipped)` - so
/// the walk resumes with the needle and the row pointing at the same character. A wrap breaks at a
/// space and eats it, and the continuation carries whatever prefix the row has - a composer's `│ `
/// border, a payload's six-space indent - so the rest is looked for anywhere in the row rather
/// than only at its first non-space.
fn continues(next: &[char], rest: &[char]) -> Option<(usize, usize)> {
    let mut k = 0usize;
    while k < rest.len() && rest[k] == ' ' {
        k += 1;
    }
    if k >= rest.len() {
        return Some((next.len(), k));
    }
    let probe = &rest[k..];
    // A place where the whole of the rest sits is the wrap; failing that, a place where its first
    // six columns sit. A one- or two-character tail has no probe to speak of, which is why the
    // whole-rest search comes first.
    if probe.len() <= next.len()
        && let Some(at) =
            (0..=next.len() - probe.len()).find(|s| next[*s..*s + probe.len()] == probe[..])
    {
        return Some((at, k));
    }
    let n = probe.len().min(6);
    if n < 2 || next.len() < n {
        return None;
    }
    let head = &probe[..n];
    let at = (0..=next.len() - n).find(|s| next[*s..*s + n] == head[..])?;
    Some((at, k))
}

/// What became of a needle on the glass.
enum Trace {
    /// It never started: the row is above the fold, or it is the other child whose title reads the
    /// same way. A vertical fact, or no fact at all.
    Nowhere,
    /// Drawn whole, wrapped where it had to be.
    Whole,
    /// Dropped at the end of a row with nothing to say the rest exists.
    Cut(String),
}

/// Follow the needle across the frame, whole or wrapped.
///
/// A candidate that stops matching *inside* a row is a different string that happens to start the
/// same way - the child titled "…the 0th wrap" and the one titled "…the 1th wrap" - so the next
/// candidate is tried. Only a stop at a row's end is a cut, and only a cut with no ellipsis is a
/// defect.
fn trace(plain: &[String], needle: &str) -> Trace {
    let nc: Vec<char> = needle.chars().collect();
    let mut cut: Option<String> = None;
    for (mut r, mut c) in starts_of(plain, needle) {
        let mut k = 0usize;
        loop {
            let row: Vec<char> = plain[r].chars().collect();
            while k < nc.len() && c < row.len() && row[c] == nc[k] {
                k += 1;
                c += 1;
            }
            if k == nc.len() {
                return Trace::Whole;
            }
            if c < row.len() {
                break; // a different string, and this candidate is not the needle
            }
            // The needle reached the row's end: it either continues on the next row or was dropped.
            let Some(next) = plain.get(r + 1) else {
                return Trace::Nowhere; // the tail is below the last row of the frame
            };
            let ncs: Vec<char> = next.chars().collect();
            match continues(&ncs, &nc[k..]) {
                Some((at, nk)) => {
                    r += 1;
                    c = at;
                    // `nk` counts only what the wrap took from the needle (the space it ate);
                    // the probe itself is re-matched by the walk from here.
                    k += nk;
                }
                None => {
                    cut = cut_at(plain, r, &nc[k..]);
                    break;
                }
            }
        }
    }
    cut.map_or(Trace::Nowhere, Trace::Cut)
}

/// The cut at the end of row `r` is honest when an ellipsis sits there, or when the row under it
/// is the seam that counts what is out of view (`… 3 lines · pgup scrolls`) - the reader is told
/// either way. `rest` is what was dropped, for the message.
fn cut_at(plain: &[String], r: usize, rest: &[char]) -> Option<String> {
    let tail = plain[r].trim_end();
    if tail.ends_with('…') || tail.ends_with("...") {
        return None;
    }
    if plain
        .get(r + 1)
        .is_some_and(|n| n.trim_start().starts_with('…'))
    {
        return None;
    }
    let dropped: String = rest.iter().collect::<String>().trim().to_string();
    Some(format!(
        "cut without an ellipsis on row {r}: {:?} is dropped there",
        clip(&dropped)
    ))
}

/// Everything one frame must hold. An empty `Vec` is a clean frame; every entry is one line of
/// the report, already named with the surface and the size.
pub(super) fn check(
    name: &str,
    w: usize,
    h: usize,
    rows: &[String],
    a: &App,
    e: &Expect,
) -> Vec<String> {
    let plain = plain_of(rows);
    let at = format!("{name} at {w}x{h}");
    let mut out: Vec<String> = Vec::new();
    let add = |out: &mut Vec<String>, why: String| out.push(format!("{at}: {why}"));

    // The frame is the terminal's, no bigger.
    if rows.len() > h {
        add(
            &mut out,
            format!("the frame is {} rows for a {}-row terminal", rows.len(), h),
        );
    }

    // No line runs past the right edge, and no row opens or closes in the middle of a grapheme.
    // A wide character cannot be split in UTF-8, so the way it *is* clipped is the row that counts
    // it as one column and lands it past the edge - which is this same check.
    for (i, row) in rows.iter().enumerate() {
        let cw = visible_width(row);
        if cw > w {
            add(
                &mut out,
                format!(
                    "row {i} is {cw} columns in a {w}-column window: {:?}",
                    clip(&plain[i])
                ),
            );
        }
        if let Some(why) = split_grapheme(&plain[i]) {
            add(&mut out, format!("row {i}: {why}: {:?}", clip(&plain[i])));
        }
        // Two boxes on one row means one was drawn over the other.
        if plain[i].contains('╭') && plain[i].contains('╰') {
            add(
                &mut out,
                format!(
                    "row {i} carries a box's top and bottom edge: {:?}",
                    clip(&plain[i])
                ),
            );
        }
    }

    // The frame's tail belongs to the composer.
    out.extend(tail_defects(&plain, a, w));

    // What the reader must be able to read at this size, whole or wrapped where it has to be.
    for n in &e.visible {
        if n.w > w || n.h > h {
            continue;
        }
        match trace(&plain, &n.text) {
            Trace::Whole => {}
            Trace::Cut(why) => add(&mut out, format!("{:?}: {}", clip(&n.text), why)),
            Trace::Nowhere => add(&mut out, format!("{:?} is not on the frame", clip(&n.text))),
        }
    }

    // What may be cut only with an ellipsis.
    for needle in &e.whole_or_ellipsis {
        if let Trace::Cut(why) = trace(&plain, needle) {
            add(&mut out, format!("{:?}: {}", clip(needle), why));
        }
    }

    // The answer, and where it is typed.
    match e.answer {
        Answer::None => {}
        // A card's own box, so that the keys and the field are on the glass together.
        Answer::Box => {
            let field = plain.iter().any(|l| {
                l.contains('╭')
                    && ["reply", "reason", "rule", "words"]
                        .iter()
                        .any(|k| l.contains(k))
            });
            if !field {
                add(
                    &mut out,
                    "the card's answer field is not on the frame".to_string(),
                );
            }
        }
        // The composer's own box, whole: the masked field's bottom edge, or the bare prompt row
        // when the ladder has given the box up. Cut through it and there is nowhere to type.
        Answer::Composer => {
            let whole = plain.iter().rev().take(3).any(|l| {
                let l = l.trim_start();
                l.starts_with('╰') || l.starts_with('›')
            });
            if !whole {
                add(
                    &mut out,
                    "the answer field is the composer and the composer is not whole on the frame"
                        .to_string(),
                );
            }
        }
    }

    // Nothing drawn outside the terminal, and no two sibling click targets in the same cells:
    // a click in an overlap is decided by draw order, which is not what the reader sees.
    for hit in &a.hits {
        let r = &hit.rect;
        if r.x + r.w > w || r.y + r.h > h {
            add(
                &mut out,
                format!(
                    "{tgt:?} target {}x{} at {},{} is outside {w}x{h}",
                    r.w,
                    r.h,
                    r.x,
                    r.y,
                    tgt = hit.target
                ),
            );
        }
    }
    for (i, x) in a.hits.iter().enumerate() {
        for y in a.hits.iter().skip(i + 1) {
            if x.target == y.target {
                continue;
            }
            if !intersects(&x.rect, &y.rect)
                || contains(&x.rect, &y.rect)
                || contains(&y.rect, &x.rect)
            {
                continue;
            }
            add(
                &mut out,
                format!(
                    "{xt:?} at {xx},{xy} +{xw}x{xh} overlaps {yt:?} at {yx},{yy} +{yw}x{yh}",
                    xt = x.target,
                    xx = x.rect.x,
                    xy = x.rect.y,
                    xw = x.rect.w,
                    xh = x.rect.h,
                    yt = y.target,
                    yx = y.rect.x,
                    yy = y.rect.y,
                    yw = y.rect.w,
                    yh = y.rect.h,
                ),
            );
        }
    }
    out
}

fn intersects(a: &crate::app::hits::Rect, b: &crate::app::hits::Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn contains(a: &crate::app::hits::Rect, b: &crate::app::hits::Rect) -> bool {
    b.x >= a.x && b.y >= a.y && b.x + b.w <= a.x + a.w && b.y + b.h <= a.y + a.h
}

/// The frame's tail belongs to the composer: the hint bar's row while the fit ladder keeps it, and
/// the composer's own box bottom or bare prompt once it has given that up. A card row under the
/// composer is a row the terminal does not have - and the row that fell off the bottom of the frame
/// is the one the operator types in. This is the check that found the backstop draining the chrome
/// to `h` when the frame also carries a header row and a body row.
pub(super) fn tail_defects(plain: &[String], a: &App, w: usize) -> Vec<String> {
    let mut out = Vec::new();
    let last = plain.last().map(|l| l.trim()).unwrap_or("");
    // A masked field - a password, a provider key, a program's stdin line - is an empty row until
    // something is typed: its only text is the dots, and the caret is the terminal's cursor rather
    // than a cell. The empty row IS the composer's own row.
    let masked = a.secret.is_some() || a.key_ask.is_some() || a.prompt.is_some();
    // The hint bar as the frame drew it: the inner width, with the gutter in front of it.
    let gutter = App::gutter(w);
    let hint = seen(&a.hint_bar(w.saturating_sub(2 * gutter).max(1)));
    let hint = hint.trim();
    if last != hint
        && !last.ends_with('╯')
        && !last.starts_with('›')
        && !(masked && last.is_empty())
    {
        out.push(format!(
            "the frame ends with {:?}, which is neither the hint bar nor the composer's own row",
            clip(last)
        ));
    }
    if last == hint {
        // The box closes directly above the hint bar. A row of a box cut through is the same
        // defect seen from the row above it.
        let above = plain.len().saturating_sub(2);
        if plain.get(above).is_some_and(|l| {
            let l = l.trim_start();
            l.starts_with('│') && !l.starts_with("│ ›")
        }) {
            out.push("the composer's box is cut through: no bottom edge above the hint bar".into());
        }
    }
    out
}

/// The frame's tail is the composer's, at the height where a card and the header together are more
/// rows than the terminal has. The first run of this gate found the backstop draining the chrome to
/// `h` while the frame also carried a header row and a body row, so `truncate(h)` cut the frame's
/// tail: the composer's bottom edge and the hint bar at one height, the whole composer at another.
#[test]
fn a_card_that_fills_the_terminal_still_leaves_the_composer_on_the_frame() {
    for (name, build) in [
        ("card-one", card_one as fn() -> (App, Expect)),
        ("card-dock-three", card_dock_three),
        ("card-secret", card_secret),
        ("card-twelve-options", card_twelve_options),
    ] {
        for h in [8usize, 10, 12, 14] {
            let (mut a, _e) = build();
            a.cfg.color = true;
            let rows = a.screen(120, h);
            let defects = tail_defects(&plain_of(&rows), &a, 120);
            assert!(
                defects.is_empty(),
                "{name} at 120x{h}: {}\n{}",
                defects.join("\n"),
                plain_of(&rows).join("\n")
            );
        }
    }
}

/// One frame of one surface, with colour on, as the head draws it for a real terminal. The gate
/// and the contact sheets go through here so the picture a person looks at is the picture the
/// checks ran over.
pub(super) fn frame(case: &Case, w: usize, h: usize) -> (App, Vec<String>, Expect) {
    let (mut a, e) = (case.build)();
    a.cfg.color = true;
    let rows = a.screen(w, h);
    (a, rows, e)
}

/// Every surface, at every size, in one report: the defects of the whole table are printed
/// together, because the twenty-second defect is the one that matters and a fail-fast gate shows
/// the first.
#[test]
fn every_surface_reflows_at_every_size() {
    let mut defects: Vec<String> = Vec::new();
    for case in cases() {
        for (w, h) in SIZES {
            let (a, rows, e) = frame(&case, w, h);
            defects.extend(check(case.name, w, h, &rows, &a, &e));
        }
    }
    assert!(
        defects.is_empty(),
        "{} reflow defects:\n{}",
        defects.len(),
        defects.join("\n")
    );
}

/// The frames on disk, for the sheets and for a person to read: `TUI_REFLOW_SHOTS=<dir>` writes
/// one `.ansi` (what the terminal is sent), one `.txt` (what the reader sees) and one `.html` per
/// frame, and a `contact.html` per surface that stacks the seven sizes under their labels. The
/// PNGs are made from the HTML by `scripts/tui-reflow-png.sh` - the pane-screenshot pipeline,
/// headless Chrome rather than a rasteriser in the test - so the test itself needs no browser.
///
/// Without the variable the test only draws the frames, which is what a plain run does anyway.
#[test]
fn write_the_frames() {
    let Some(dir) = std::env::var_os("TUI_REFLOW_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    for case in cases() {
        let here = dir.join(case.name);
        std::fs::create_dir_all(&here).expect("the sheet directory");
        let mut sheet = format!("<h2>{}</h2>\n", super::reflow_shot::escape(case.name));
        for (w, h) in SIZES {
            let (_a, rows, _e) = frame(&case, w, h);
            let ansi = rows.join("\n");
            std::fs::write(here.join(format!("{w}x{h}.ansi")), format!("{ansi}\n")).unwrap();
            std::fs::write(
                here.join(format!("{w}x{h}.txt")),
                format!("{}\n", plain_of(&rows).join("\n")),
            )
            .unwrap();
            let body = super::reflow_shot::page(&rows, w, h);
            std::fs::write(here.join(format!("{w}x{h}.html")), &body).unwrap();
            sheet.push_str(&super::reflow_shot::block(&rows, &format!("{w}×{h}")));
        }
        let (sw, sh) = super::reflow_shot::sheet_size(&SIZES);
        std::fs::write(
            here.join("contact.html"),
            super::reflow_shot::document_with(&sheet, sw, sh),
        )
        .unwrap();
    }
}
