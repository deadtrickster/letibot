//! The app's tests, one file per theme, and the fixtures they share. Each theme file
//! reaches the fixtures, the app and the imports below through `use super::*`.

use super::*;

use crate::ui::loading::{ATTACH_IMPATIENT, BODY_PATIENCE, CAT_FRAMES, CAT_SLOT};
use crate::ui::render::{RenderConfig, sgr, visible_width, wrap};
use crate::ui::screen::HOLD_MARKER;

use letibot_sessionlog::client::Unreadable;

use letibot_sessionlog::event::{DeltaTarget, SessionEvent, Usage};

use letibot_sessionlog::hub::Hub;

use letibot_sessionlog::protocol::Caps;

use letibot_sessionlog::protocol::ServerFrame;

use letibot_sessionlog::registry::{SessionBrief, SessionWiring};

use letibot_sessionlog::testing;

use letibot_sessionlog::view::{
    CallState, OpenDecision, SettledDecision, Snapshot, SnapshotItem, Warned,
};

use letibot_transcript::{TranscriptItem, UserPart};

use rano::style::Role;

use letibot_ui::text::without_control_lines;

// The compact numbers the head prints - rano's, where letibot's `progress` went.
use rano::agent::card;
use rano::agent::header as progress;
use rano::width::text as width;

pub(crate) fn app() -> App {
    let mut a = App::new(RenderConfig {
        width: 80,
        color: false,
        ..RenderConfig::default()
    });
    // The closed room-list poll is the rooms tests' business: it would answer every clock
    // tick a test asserts is quiet.
    a.rooms.next_poll_ms = u64::MAX;
    // The box half of the printed handle, pinned so a test never reads this machine's name.
    a.seat_host = "lab2x1".into();
    // A test has one frame, not a loop: the stack is built where the frame stands. The two tests
    // in `tests::host_build` turn this off, because the thread is what they are about.
    a.host_inline.set(true);
    a
}

/// Every link opener on a frame, as its `(parameters, URL)`, in the order the frame carries them.
/// The shape is `ESC ]8 ; params ; URL ST`: `app::ranolinks` puts an `id=` in the parameters and
/// rewrites a file URL to `rano://`. A closer - whose URL is empty - is not an opener.
fn openers(frame: &str) -> Vec<(String, String)> {
    frame
        .split("\u{1b}]8;")
        .skip(1)
        .filter_map(|rest| rest.split_once("\u{1b}\\").map(|(p, _)| p))
        .filter_map(|p| p.split_once(';'))
        .filter(|(_, uri)| !uri.is_empty())
        .map(|(params, uri)| (params.to_string(), uri.to_string()))
        .collect()
}

/// Every URL on the frame, in order.
fn urls(frame: &str) -> Vec<String> {
    openers(frame).into_iter().map(|(_, url)| url).collect()
}

/// The newest notice, read whole - every notice is one line now, so a test that reads
/// a notice's words opens it the way the operator does (`alt-n`), reads the popup and closes it.
fn newest_notice(a: &mut App) -> String {
    a.screen(120, 30);
    a.key(Key::AltN);
    let text = match a.diff_popup.as_ref().map(|p| &p.body) {
        Some(crate::app::diff_popup::PopupBody::Notice { text, .. }) => text.clone(),
        _ => panic!("alt-n opened no notice"),
    };
    a.key(Key::Esc);
    text
}

fn decision_with(kinds: &[letibot_sessionlog::event::OptionKind]) -> OpenDecision {
    use letibot_sessionlog::event::DecisionOption;
    OpenDecision {
        req_id: "d1".into(),
        kind: "permission".into(),
        call_id: None,
        access: String::new(),
        summary: "edit a file".into(),
        target: String::new(),
        write_targets: Vec::new(),
        edits: Vec::new(),
        detail: String::new(),
        options: kinds
            .iter()
            .map(|k| DecisionOption {
                option_id: match k {
                    letibot_sessionlog::event::OptionKind::AllowOnce => "allow_once",
                    letibot_sessionlog::event::OptionKind::AllowSession => "allow_session",
                    letibot_sessionlog::event::OptionKind::AllowAlways => "allow_always",
                    letibot_sessionlog::event::OptionKind::RejectOnce => "deny",
                    letibot_sessionlog::event::OptionKind::RejectAlways => "deny_always",
                }
                .to_string(),
                label: match k {
                    letibot_sessionlog::event::OptionKind::AllowOnce => "Allow once",
                    letibot_sessionlog::event::OptionKind::AllowSession => "Allow session",
                    letibot_sessionlog::event::OptionKind::AllowAlways => "Always allow",
                    letibot_sessionlog::event::OptionKind::RejectOnce => "Deny",
                    letibot_sessionlog::event::OptionKind::RejectAlways => {
                        "Deny, and tell the model why"
                    }
                }
                .into(),
                kind: *k,
            })
            .collect(),
        options_note: String::new(),
        choices: vec![],
        because: String::new(),
        advice: None,
        // The fixture is this session's own call - see `SubagentAsk` for the card a
        // child's gate posts here instead.
        subagent: None,
        shadow: None,
        deadline: None,
        on_timeout: letibot_sessionlog::event::OnTimeout::Deny,
        asked_ts: 0,
    }
}

fn path_fixture() -> std::path::PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "lb-paths-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("stroppy/build")).unwrap();
    std::fs::write(d.join("stroppy/build/stroppy"), "").unwrap();
    std::fs::write(d.join("README.md"), "").unwrap();
    std::fs::write(d.join("README.old"), "").unwrap();
    std::fs::write(d.join(".hidden"), "").unwrap();
    std::fs::write(d.join("my file.txt"), "").unwrap();
    d
}

/// A directory and a symlink naming it, so a test on any box can spell one place two ways: a Mac's
/// `/tmp` is `/private/tmp`, and `scratch_root` reaches a long `TMPDIR` through a link too.
fn symlinked_dir(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = letibot_sessionlog::testing::scratch_root();
    let real = root.join(format!("lb-real-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&real);
    std::fs::create_dir_all(&real).unwrap();
    let real = std::fs::canonicalize(&real).unwrap();
    let link = root.join(format!("lb-link-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&real, &link).unwrap();
    (real, link)
}

/// Type into the composer the way a person does, one key at a time: the composer is a state machine
/// with undo batching and a paste ledger, so a test that reaches past it is not testing what runs.
fn typed(a: &mut App, text: &str) {
    for c in text.chars() {
        a.key(Key::Char(c));
    }
}

/// The frame as one string, without the composer's bottom edge. A warning's CODE is on that edge
/// while the alarm is up (`⚠ failed: the-code · /status`), and a test asking whether a warning drew
/// a ROW of the conversation is asking about the rows, not about the pointer to `/status`.
fn without_the_edge(frame: &[String]) -> String {
    frame
        .iter()
        .filter(|l| !l.contains('╰'))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

/// The keys into the front card's reply box, the way a person reaches it: `↑` when the composer has
/// the keys, then `tab` from the card's marked row. Whatever is marked stays marked.
fn into_the_box(a: &mut App) {
    if !a.card_focus {
        a.key(Key::Up);
    }
    if !a.card_in_field {
        a.key(Key::Tab);
    }
    assert!(
        a.card_focus && a.card_in_field,
        "the keys are not in the card's reply box"
    );
}

/// Open the model card's `not connected` row, where the providers this box holds no key for are.
fn open_not_connected(a: &mut App) {
    let (_, takes) = a.model_rows();
    a.mode_sel = takes
        .iter()
        .position(|t| t.name() == "not connected")
        .expect("the not connected row");
    assert_eq!(a.key(Key::Enter), None);
}

// ─────────────────────────── `!term`, the pane ───────────────────────────

/// Open a pane the way the operator does, and feed it the bytes a program would draw. The submit is
/// a real key path - typed characters and an Enter - because the recognition at the composer is half
/// of what these tests are about.
fn pane(a: &mut App, bytes: &[u8]) -> Action {
    typed(a, "!term mc");
    let opened = a.key(Key::Enter).expect("the verb opens a pane");
    // The daemon numbers the pane before its first byte (protocol 44).
    a.apply(ServerFrame::TermAttached {
        pane: 1,
        command: "mc".into(),
        opened: true,
    });
    a.apply(ServerFrame::TermOutput {
        pane: 1,
        bytes: bytes.to_vec(),
    });
    opened
}

/// Drive an app from a hub the way the real driver does.
fn feed(app: &mut App, hub: &Hub, head_id: &str) -> (u64, u64) {
    let (mut r, mut f) = (0, 0);
    while let letibot_sessionlog::hub::Delivery::Events(b) = hub.next_batch(head_id, 512) {
        for env in b.events() {
            match app.apply(ServerFrame::Event(env.clone())) {
                Disposition::Rendered => r += 1,
                Disposition::Filtered => f += 1,
                Disposition::Control => {}
            }
        }
        if b.len() < 512 {
            break;
        }
    }
    (r, f)
}

/// A parent with two subagents, plus a second conversation with a child of its own  -
/// the list the daemon sends on every `Hello`, which is the durable half of the tree.
fn a_family() -> Vec<SessionBrief> {
    let mut one = brief("s-sub-1", "find the bug in the reader", true);
    one.parent_session_id = Some("s".into());
    let mut two = brief("s-sub-2", "audit the store", false);
    two.parent_session_id = Some("s".into());
    let mut far = brief("s-other-sub", "someone else's child", true);
    far.parent_session_id = Some("s-other".into());
    vec![
        brief("s", "parent", false),
        one,
        two,
        brief("s-other", "other conversation", false),
        far,
    ]
}

/// The head in the child's session, with the daemon's list in hand - the state Enter
/// leaves it in when the `Switch` is answered.
fn inside_a_subagent() -> App {
    let mut a = app();
    a.apply(hello("s", a_family(), Hub::new("s").snapshot()));
    a.apply(hello("s-sub-1", a_family(), Hub::new("s-sub-1").snapshot()));
    a
}

/// The parse, as the pane would draw it with no colour - so a test asserts
/// the rows and not the escape codes.
fn todo_plain(body: &str) -> String {
    render_todo_md(body)
        .into_iter()
        .flat_map(|r| {
            let pad = " ".repeat(r.indent);
            let head = match r.mark {
                Some(m) => format!("{pad}{} {}", m.glyph(), r.text),
                None => format!("{pad}{}", r.text),
            };
            // The body too, so a test can assert what an unfolded item shows.
            std::iter::once(head).chain(r.body.into_iter().map(move |l| format!("{pad}    {l}")))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn finished_costing(turn: &str, micros: Option<u64>) -> SessionEvent {
    SessionEvent::TurnFinished {
        turn_id: turn.into(),
        finish_reason: letibot_sessionlog::event::FinishReason::Eos,
        usage: Usage {
            prompt_tokens: 100,
            cached_tokens: 0,
            predicted_tokens: 10,
            cost_micros_usd: micros,
            ..Default::default()
        },
        timings: letibot_sessionlog::event::Timings {
            prompt_ms: 1.0,
            predicted_ms: 1.0,
            wall_ms: 2,
        },
        ends_turn: true,
        prefix_check: None,
        dialect_template_sha: String::new(),
    }
}

/// Feed the two rows a `!` line produces, the way the daemon's append reaches a head: the operator's
/// own `User` row, then the `bash` result with its `origin` set. No proposing assistant row exists,
/// which is what makes this the shape a switched-in head receives too.
fn bang_rows(a: &mut App, seq: u64, id: &str, line: &str, payload: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        testing::appended(&format!("{id}u"), "user"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: format!("{id}u"),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![letibot_transcript::UserPart::Text {
                    text: line.to_string(),
                }],
            }),
        },
    )));
    a.apply(ServerFrame::Event(env(
        seq + 2,
        testing::appended(id, "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 3,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: format!("{id}c"),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: payload.into(),
                edits: Vec::new(),
                origin: Some(letibot_transcript::CallOrigin::Operator { who: "dead".into() }),
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
}

/// The control for the operator-act ruling: the same row with no `origin`, which is a
/// call the MODEL proposed - and also every row written before `CallOrigin` existed, since
/// a missing key reads as `None`. No `User` row goes with it: nobody at the keyboard acted.
fn model_bash_rows(a: &mut App, seq: u64, id: &str, payload: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        testing::appended(id, "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: format!("{id}c"),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: payload.into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
}

/// Every escape sequence this head has any business emitting: the `sgr` constants and every
/// sequence `Palette::open` can produce for a role. A foreign program's escape never reaches the
/// terminal; what does reach it is a sequence this head chose, and the list is short enough to write.
fn head_vocabulary() -> Vec<String> {
    let mut v: Vec<String> = [
        sgr::RESET,
        sgr::BOLD,
        sgr::DIM,
        sgr::ITALIC,
        sgr::BOLD_ITALIC,
        sgr::CYAN,
        sgr::GREEN,
        sgr::YELLOW,
        sgr::RED,
        sgr::MAGENTA,
        sgr::GREY,
        sgr::REVERSE,
    ]
    .map(String::from)
    .to_vec();
    for r in [
        Role::Plain,
        Role::Faint,
        Role::Strong,
        Role::Heading,
        Role::Subheading,
        Role::UserAccent,
        Role::UserBlock,
        Role::Success,
        Role::Info,
        Role::Pending,
        Role::Warning,
        Role::Failure,
        Role::Attention,
        Role::Reasoning,
        Role::Code,
        Role::Added,
        Role::Removed,
        Role::Emphasis,
        Role::Keyword,
        Role::StringLit,
        Role::NumberLit,
        Role::Comment,
        Role::TypeName,
        Role::FuncName,
    ] {
        let o = rano::style::Palette::Colour.open(r);
        if !o.is_empty() {
            v.push(o);
        }
    }
    v
}

/// Take this head's own vocabulary off a row; nothing a terminal would act on may be left. A
/// `String::replace` per sequence rather than a parser in the test: the question is membership, and
/// a second parser here would be a second thing to keep in step with the first.
fn only_the_heads_own_escapes(row: &str) -> bool {
    let mut rest = row.to_string();
    for own in head_vocabulary() {
        rest = rest.replace(&own, "");
    }
    !rest.contains('\u{1b}')
        && !rest
            .chars()
            .any(|c| ('\u{80}'..='\u{9f}').contains(&c) || c == '\u{7f}')
}

/// The operator's own `ls -la`, byte for byte, as they pasted it: the header line and three
/// directory rows with every `ESC` the program wrote, including `ls`'s own `ESC[0m` before the
/// colour. Its paste reads `[0m[01;34m.` because a sequence's introducer is invisible in a transcript.
const OPERATOR_LS_LA: &str = "total 124\n\
        drwxrwxr-x 22 dead dead  4096 Oct  6 09:46 \u{1b}[0m\u{1b}[01;34m.\u{1b}[0m\n\
        drwxrwxr-x  3 dead dead  4096 Oct  4 22:22 \u{1b}[01;34mcrates\u{1b}[0m\n\
        drwxrwxr-x 14 dead dead  4096 Oct  6 11:11 \u{1b}[01;34mletibot\u{1b}[0m\n";

/// A `bash` result row, with the payload as the store holds it.
fn bash_result(payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: "bang-1".into(),
        name: "bash".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: Some(letibot_transcript::CallOrigin::Operator { who: "dead".into() }),
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

/// What a reader actually sees on a row - every escape this head wrote taken off it, through the
/// transcript crate's own sequence parser. A `[` left in the result is a sequence's body that
/// reached the glass as text, which is exactly the defect this guards.
fn seen(row: &str) -> String {
    letibot_transcript::sanitize::without_control(row)
}

/// The short spellings `command()` keeps taking and the table deliberately does not
/// carry: offering both spellings doubles the list to teach the same actions.
const HEAD_COMMAND_ALIASES: &[&str] = &["?", "h", "q", "r", "s", "t", "v", "i"];

/// Content this head did not write must not reconfigure the terminal: `paint_full` writes each row
/// verbatim, so an escape in model prose went straight to whatever terminal was attached. The
/// sequence used is the window-title request, the one an operator can watch happen.
const EVIL: &str = "\u{1b}]0;pwned\u{7}";

const EVIL_HEAD: &str = "\u{1b}]0;";

fn render_one(item: letibot_transcript::TranscriptItem) -> String {
    item_rows(false, item).join("\n")
}

/// The rows one transcript item renders to, at a chosen colour setting. Colour is a parameter
/// because the falsification test needs both: with no colour the head emits no escapes at all, so
/// "not one ESC" is a precise assertion; with colour it emits its own and the assertion narrows.
fn item_rows(colour: bool, item: letibot_transcript::TranscriptItem) -> Vec<String> {
    item_rendered(colour, item).1
}

/// The row's class and its lines - [`item_rows`] with the class kept. The class is what a reader
/// sees as the treatment rather than as the text, so a test asserting only the lines cannot tell a
/// parent's message from a prompt that happened to say the same words.
fn item_rendered(
    colour: bool,
    item: letibot_transcript::TranscriptItem,
) -> (crate::ui::transcript::item::RowClass, Vec<String>) {
    use letibot_transcript::ToolEditExcerpt;
    let cfg = RenderConfig {
        width: 120,
        color: colour,
        ..RenderConfig::default()
    };
    let targets = std::collections::HashMap::new();
    let answered = std::collections::HashSet::new();
    // A file whose bytes carry the sequence, because the diff is the one surface
    // where the content is neither the model's nor the daemon's - it is whatever
    // is on disk.
    let excerpt = ToolEditExcerpt {
        path: format!("src/{EVIL}thing.rs"),
        created: false,
        before_start: 1,
        after_start: 1,
        before_lines: 2,
        after_lines: 2,
        truncated: false,
        before: format!("let a = 1;{EVIL}\nlet b = 2;\n"),
        after: format!("let a = 3;{EVIL}\nlet b = 2;\n"),
        note: String::new(),
    };
    let edit = item_kind_is_edit(&item).then_some(&excerpt);
    let has_edit = edit.is_some();
    let it = SnapshotItem {
        citations: Vec::new(),
        item_id: "s.1".into(),
        kind: "row".into(),
        ledger_head: String::new(),
        ts: 0,
        item: Some(item),
    };
    let ctx = ItemCtx {
        cards: &Cards::readers_only(),
        pdf: &crate::app::pdf::PdfCards::default(),
        preview: &crate::app::preview::Previews::default(),
        mermaid: &crate::app::mermaid::MermaidCards::default(),
        proposals: &crate::app::proposal::ProposalCards::default(),
        media: &crate::app::media::MediaCards::default(),
        cfg: &cfg,
        pending: &Default::default(),
        think: Fold::Open,
        tools: Fold::Open,
        raw: true,
        targets: &targets,
        command: None,
        offer_mark: None,
        // One row on its own: there is no round above it to read a call's rows from.
        asked: &[],
        // Nor a call to open the whole of, for the same reason.
        call_brief: None,
        answered: &answered,
        subagents: &[],
        job_tails: &Default::default(),
        drawn_live: false,
        elapsed_ms: None,
        edits: if has_edit {
            std::slice::from_ref(&excerpt)
        } else {
            &[]
        },
        job_edits: &Default::default(),
        decision: None,
        workspace: "",
        bound: None,
        echo_mark: QUEUED,
        vis: Visibility::lifted(),
        diff_split: true,
        payload_view: None,
        payload_max: None,
        window_rows: usize::MAX,
        payload_newest: None,
        replied_to: None,
    };
    item_lines(&it, &ctx)
}

fn item_kind_is_edit(i: &letibot_transcript::TranscriptItem) -> bool {
    use letibot_transcript::TranscriptItem as T;
    matches!(i, T::ToolResult { name, .. } if matches!(name.as_str(), "edit" | "write"))
}

/// The store's own vocabulary of hostile bytes, found in the operator's store rather than invented
/// for a test. SGR and reset are in it because they are what a coloured command emits; the rest are
/// the things a terminal does rather than shows.
const HOSTILE: &str = " A\u{1b}[31mred\u{1b}[0m \u{1b}[8m(hidden) \u{1b}[2J \
        \u{1b}[?1002h \u{1b}[?1006h \u{1b}[?1049h \u{1b}[?2004h \u{1b}[?2026h \
        \u{1b}]0;pwned\u{7} \u{9b}31m \u{9c} \u{7f} end";

/// Sequences a frame body never contains, whatever the palette is doing. An SGR pair in model prose
/// is indistinguishable from this head's own red, so it is caught by the colourless check instead;
/// what is left is unambiguous, and finding one proves somebody else's bytes reached the terminal.
const NEVER_IN_A_FRAME: &[(&str, &str)] = &[
    ("an OSC window title", "\u{1b}]"),
    ("mouse tracking", "\u{1b}[?1002"),
    ("SGR mouse", "\u{1b}[?1006"),
    ("the alternate screen", "\u{1b}[?1049"),
    ("bracketed paste", "\u{1b}[?2004"),
    ("synchronised update", "\u{1b}[?2026"),
    ("conceal", "\u{1b}[8m"),
    ("a screen clear", "\u{1b}[2J"),
    ("a C1 CSI", "\u{9b}"),
    ("a C1 ST", "\u{9c}"),
    ("a DEL", "\u{7f}"),
];

/// The first thing in these rows a terminal would act on and this head did not
/// write - or `None` when the rows are clean.
fn unauthored(rows: &[String]) -> Option<String> {
    for r in rows {
        for (what, seq) in NEVER_IN_A_FRAME {
            if r.contains(seq) {
                return Some(format!("{what}: {seq:?} in {r:?}"));
            }
        }
        if let Some(c) = r
            .chars()
            .find(|c| *c == '\u{7f}' || ('\u{80}'..='\u{9f}').contains(c))
        {
            return Some(format!("a C1/DEL byte {c:?} in {r:?}"));
        }
    }
    None
}

/// How many markers a screen carries, counted by the COUNTS: a marker is a bracket holding a digit
/// and one of the count nouns, at any rung of the ladder (`2 tool calls` down to `2t`). Counting
/// `[` alone would count a payload's own text.
fn markers(screen: &str) -> usize {
    screen.lines().filter(|l| is_marker(l)).count()
}

/// One line, as a marker: `[…]` holding a digit and a count noun.
fn is_marker(line: &str) -> bool {
    let Some(open) = line.find('[') else {
        return false;
    };
    let Some(close) = line[open + 1..].find(']') else {
        return false;
    };
    let inner = &line[open + 1..open + 1 + close];
    inner.starts_with(|c: char| c.is_ascii_digit())
        && ["tool", "call", "thinking", "line", "calls", "lines"]
            .iter()
            .any(|w| inner.contains(w))
}

fn a_result_row(a: &mut App, seq: u64, id: &str, payload: &str) {
    a.apply(ServerFrame::Event(env(
        seq,
        testing::proposed_on("t1", "c1", "bash", "cargo test"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        testing::appended(id, "tool_result"),
    )));
    a.apply(ServerFrame::Event(env(
        seq + 2,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: payload.into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            }),
        },
    )));
}

/// An assistant row carrying one `bash` call, the way the session's log carries it.
fn bash_row(cmd: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![letibot_transcript::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: format!(r#"{{"command": {cmd:?}}}"#),
        }],
        truncated: false,
    }
}

/// A `Hello` carrying a snapshot of `n` body-less rows. A snapshot of rows with no bodies is a bulk
/// announcement, so it is built through a real `Hub` and is the daemon's own shape rather than a
/// hand-rolled one.
fn snapshot_hello(tag: &str, n: usize) -> ServerFrame {
    let hub = Hub::new(tag);
    for i in 0..n {
        hub.publish(SessionEvent::TranscriptAppended {
            item_id: format!("{tag}.{i}"),
            kind: "user".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        });
    }
    let att = hub.attach("tui", "test", Caps::default(), 0);
    assert_eq!(
        att.snapshot
            .as_ref()
            .expect("a snapshot")
            .items
            .iter()
            .filter(|i| i.item.is_none())
            .count(),
        n,
        "the premise: the snapshot carries {n} rows with no body"
    );
    ServerFrame::Hello {
        protocol_version: letibot_sessionlog::protocol::PROTOCOL_VERSION,
        session_id: tag.into(),
        head_id: att.head_id.clone(),
        dropped: att.dropped,
        snapshot: Some(Box::new(att.snapshot.expect("a snapshot"))),
        resumed_from: att.resumed_from,
        scrubbed: att.scrubbed,
        wiring: Default::default(),
        sessions: Vec::new(),
    }
}

/// A fixture with the two things the operator's screen had in it: a heading
/// and an inline code span, inside the model's reasoning.
const REASONING_WITH_MARKDOWN: &str = "## The plan\n\nFirst read `crates/tui/src/render.rs`, then look at the `Decor` type, because **that** is where the style has to be restored, and the rest of this sentence has to stay the reasoning colour even though it wraps onto another row.\n\n### Then\n\nOrdinary prose, still grey.\n\n";

fn brief(id: &str, title: &str, running: bool) -> SessionBrief {
    SessionBrief {
        session_id: id.into(),
        title: title.into(),
        created_ms: 0,
        live: true,
        stored_items: 0,
        status: letibot_sessionlog::SessionStatus {
            session_id: id.into(),
            seq: 4,
            items: 6,
            heads: 1,
            running,
            model: "qwen-3.8-flash-next".into(),
            held_rooms: 0,
            last_ms: 0,
        },
        wiring: wiring(),
        parent_session_id: None,
        context_tokens: None,
        context_cached: None,
        stored_end: None,
        nags_paused: None,
        waits_on_operator: 0,
        pending: Vec::new(),
        slug: String::new(),
        origin: letibot_sessionlog::SessionOrigin::Operator,
        moved_ms: 0,
        role: String::new(),
        shadow: None,
        forked_from: None,
    }
}

fn wiring() -> SessionWiring {
    SessionWiring {
        model: "qwen-3.8-flash-next".into(),
        dialect: "qwen3.8".into(),
        endpoint: "127.0.0.1:8080".into(),
        workspace: "/home/dead/Projects/letibot".into(),
    }
}

/// The daemon's door row, as `harnessd` publishes it: the only way a head learns any of this is the
/// row, because it holds no schema. Empty `field` and `why_json` is the no-bare-form case.
fn door_row(name: &str, field: &str, kind: &str) -> ServerFrame {
    ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::HEAD_RUN_TOOLS_KEY.into(),
            value: name.into(),
            source: "default".into(),
            editable: String::new(),
            choices: Vec::new(),
            tools: vec![letibot_sessionlog::HeadRunTool {
                name: name.into(),
                field: field.into(),
                kind: kind.into(),
                defaults: Default::default(),
                why_json: if field.is_empty() {
                    format!("`{name}` takes its arguments as JSON: it needs 2 fields (a, b)")
                } else {
                    String::new()
                },
            }],
        }],
    }
}

fn hello(session: &str, sessions: Vec<SessionBrief>, snapshot: Snapshot) -> ServerFrame {
    hello_at(
        session,
        sessions,
        snapshot,
        letibot_sessionlog::protocol::PROTOCOL_VERSION,
    )
}

/// The same, with the version the daemon claims. A separate helper rather than a parameter on
/// `hello`, because a default argument that could be forgotten is how a test ends up asserting
/// against a skew it did not mean to create.
fn hello_at(
    session: &str,
    sessions: Vec<SessionBrief>,
    snapshot: Snapshot,
    protocol_version: u32,
) -> ServerFrame {
    ServerFrame::Hello {
        protocol_version,
        session_id: session.into(),
        head_id: "h1".into(),
        dropped: 0,
        snapshot: Some(Box::new(snapshot)),
        resumed_from: None,
        scrubbed: Default::default(),
        wiring: wiring(),
        sessions,
    }
}

/// A card whose content is taller than the screen, on the glass. The screen-fit loop trims from the
/// end, and the end of a card is the ladder, the deadline and the hint - so a card that outgrows the
/// screen must keep its options and say how many lines are out of view.
fn tall_card(tall: bool) -> App {
    use letibot_sessionlog::event::OptionKind;
    let mut a = app();
    let mut d = decision_with(&[
        OptionKind::AllowOnce,
        OptionKind::AllowSession,
        OptionKind::RejectOnce,
    ]);
    d.summary = "edit a file".into();
    d.target = "crates/tui/src/app.rs".into();
    d.detail = if tall {
        (0..40)
            .map(|i| format!("  line {i} of layer A's reading of this call"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        "the reading".into()
    };
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::DecisionRequested {
            write_targets: Vec::new(),
            edits: Vec::new(),
            req_id: d.req_id.clone(),
            kind: d.kind.clone(),
            call_id: None,
            access: "write".into(),
            summary: d.summary.clone(),
            target: d.target.clone(),
            detail: d.detail.clone(),
            options: d.options.clone(),
            options_note: d.options_note.clone(),
            choices: Vec::new(),
            because: String::new(),
            advice: None,
            subagent: None,
            shadow: None,
            deadline: None,
            on_timeout: d.on_timeout,
        },
    )));
    a
}

/// A `Subagent` event as the daemon publishes one: the state word, and the child's answer's first
/// line on a completion only. `answer.is_some()` is exactly *the completion arrived*, so a row can
/// be asked whether a child has finished without consulting a clock.
fn child_event(id: &str, state: &str, answer: Option<&str>) -> SessionEvent {
    SessionEvent::Subagent {
        subagent_id: id.into(),
        state: state.into(),
        prompt: "find the bug in the reader".into(),
        role: "coder".into(),
        task: "find the bug in the reader".into(),
        model: String::new(),
        answer: answer.map(str::to_string),
        slug: String::new(),
    }
}

/// The footer's `N subagents running` line, off the glass - read from the frame rather
/// than recomputed, so the assertion is about what the operator sees.
fn count_row(a: &mut App) -> String {
    let screen = a.screen(100, 24);
    screen
        .iter()
        .find(|l| l.contains("subagent running") || l.contains("subagents running"))
        .cloned()
        .unwrap_or_default()
}

fn mode_settings(value: &str, choices: &[&str]) -> ServerFrame {
    ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: "mode".into(),
            value: value.into(),
            source: "project store (modes.tsv)".into(),
            editable: "/mode NAME".into(),
            choices: choices.iter().map(|s| (*s).to_string()).collect(),
            tools: Vec::new(),
        }],
    }
}

fn model_settings(value: &str, choices: &[&str]) -> ServerFrame {
    ServerFrame::Settings {
        rows: vec![letibot_sessionlog::protocol::SettingRow {
            key: "model".into(),
            value: value.into(),
            source: String::new(),
            editable: "/models PROVIDER/MODEL".into(),
            choices: choices.iter().map(|s| (*s).to_string()).collect(),
            tools: Vec::new(),
        }],
    }
}

/// The model card as a daemon on this build sends it: the choices, and one line of facts beside
/// each. Two rows and not one field, so what a person types stays exactly the switch name.
fn model_facts_settings(value: &str, choices: &[&str], facts: &[&str]) -> ServerFrame {
    ServerFrame::Settings {
        rows: vec![
            letibot_sessionlog::protocol::SettingRow {
                key: letibot_sessionlog::protocol::MODEL_KEY.into(),
                value: value.into(),
                source: String::new(),
                editable: "/models PROVIDER/MODEL".into(),
                choices: choices.iter().map(|s| (*s).to_string()).collect(),
                tools: Vec::new(),
            },
            letibot_sessionlog::protocol::SettingRow {
                key: letibot_sessionlog::protocol::MODEL_FACTS_KEY.into(),
                value: "the vendored snapshot".into(),
                source: String::new(),
                editable: String::new(),
                choices: facts.iter().map(|s| (*s).to_string()).collect(),
                tools: Vec::new(),
            },
        ],
    }
}

/// `Mode::NAMED`'s names verbatim, spaces and all. A fixture list that agreed with the code's
/// assumption instead of with the daemon's bytes is how a defect where the current mode's name
/// contains a space passed a suite that looked like it covered the card.
const MODES: &[&str] = &[
    "read-only",
    "always-ask",
    "writes allowed",
    "automode",
    "automode-edits",
    "allow-all",
];

fn the_counts_are_plain_and_the_seam_is_faint_body() {
    let mut a = app();
    a.cfg.color = true;
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        SessionEvent::TranscriptAppended {
            item_id: "s.0".into(),
            kind: "assistant".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        },
    )));
    a.apply(ServerFrame::Event(env(
        2,
        SessionEvent::TranscriptContent {
            item_id: "s.0".into(),
            item: Box::new(TranscriptItem::Assistant {
                text: "first the helpers:".into(),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        },
    )));
    a_result_row(&mut a, 3, "s.1", "one");
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.invalidate_history();
    let screen = a.screen(120, 30).join("\n");
    // On a row of its own, under the reply's air: the counts are in the sentence's own register (the
    // plain one) and only the seam is in the faint one - the placement is the foot's, not a glue into
    // the sentence's last column (`the_counts_after_the_models_own_sentence_stand_under_their_air`).
    let lines: Vec<&str> = screen.lines().collect();
    let prose = lines
        .iter()
        .position(|l| l.contains("first the helpers:"))
        .expect("the prose is on the screen");
    assert!(
        lines[prose + 1].trim().is_empty(),
        "the reply's air is not the row under its prose: {:?}",
        &lines[prose..(prose + 3).min(lines.len())]
    );
    assert!(
        lines[prose + 2].trim_start().starts_with("[1 tool call]"),
        "the counts are not on a row of their own under the air: {:?}",
        &lines[prose..(prose + 3).min(lines.len())]
    );
    // And the negation, so a future decision to dim the counts fails here rather than
    // passing on a substring: the faint code must not open the marker.
    assert!(
        !screen.contains("\x1b[2m[1 tool call]"),
        "the counts were painted faint: {screen:?}"
    );

    // Alone, after the operator's message - the other placement, same registers.
    let mut b = app();
    b.cfg.color = true;
    b.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    for (seq, id, kind, item) in [
        (
            1u64,
            "s.0",
            "user",
            TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![letibot_transcript::UserPart::Text {
                    text: "run the tests".into(),
                }],
            },
        ),
        (
            3,
            "s.1",
            "tool_result",
            TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "bash".into(),
                outcome: letibot_transcript::ToolOutcome::Ok,
                payload: "output".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            },
        ),
    ] {
        b.apply(ServerFrame::Event(env(
            seq,
            SessionEvent::TranscriptAppended {
                item_id: id.into(),
                kind: kind.into(),
                ledger_head: String::new(),
                item: None,
                body_bytes: 0,
            },
        )));
        b.apply(ServerFrame::Event(env(
            seq + 1,
            SessionEvent::TranscriptContent {
                item_id: id.into(),
                item: Box::new(item),
            },
        )));
    }
    b.visibility = Visibility::of(Profile::CONVERSATION);
    b.invalidate_history();
    let screen = b.screen(120, 30);
    let line = screen
        .iter()
        .find(|l| l.contains("[1 tool call]"))
        .expect("the counts are on the screen");
    assert!(
        line.contains("[1 tool call]"),
        "the lone marker's registers are wrong: {line:?}"
    );
    // And it is genuinely its own line, not glued to the operator's words.
    let theirs = screen
        .iter()
        .position(|l| l.contains("run the tests"))
        .expect("the message is on the screen");
    assert!(
        !screen[theirs].contains("tool call"),
        "the counts are on the operator's own line: {:?}",
        screen[theirs]
    );
}

/// A turn mid-run, as the daemon drives one: the narration that introduces the work, one round's
/// result row, and reasoning streaming with no row of its own yet. The run is the hidden row after
/// the prose, so a marker beside it reads `[N thinking lines]` next to `[1 tool call]`.
fn a_turn_mid_run(a: &mut App) {
    a.visibility = Visibility::of(Profile::CONVERSATION);
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.apply(ServerFrame::Event(env(
        1,
        testing::appended("s.0", "assistant"),
    )));
    a.record_item(
        "s.0",
        TranscriptItem::Assistant {
            text: "let me check that for you:".into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    // ROUND 1, carrying the prompt's own stamp - see `TurnPane::turn_rows`.
    a.apply(ServerFrame::Event(env_at(
        2,
        1_000,
        SessionEvent::TurnStarted {
            turn_id: "r1".into(),
            model: "qwen3-next-80b".into(),
            ledger_head: "0000".into(),
            began_ms: Some(1_000),
        },
    )));
    a.apply(ServerFrame::Event(env(
        3,
        testing::appended("s.1", "tool_result"),
    )));
    a.record_item(
        "s.1",
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "SOMETHING LONG ENOUGH TO HIDE THE ROW".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    // The work in flight: thinking, and no row of its own - the pane's half of the counts.
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::Delta {
            turn_id: "r1".into(),
            target: DeltaTarget::Reasoning,
            text: "the first call told me it is in the reader, so let me check the caller\n\
                       and the place it is constructed before I touch anything at all"
                .into(),
        },
    )));
}

/// Announce a transcript row and attach its body, the way the daemon's
/// append reaches a head.
fn shell_row(a: &mut App, seq: u64, id: &str, kind: &str, item: TranscriptItem) {
    a.apply(ServerFrame::Event(env(seq, testing::appended(id, kind))));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(item),
        },
    )));
}

/// An operator's own row, the way the session's log carries it.
fn operator_row(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

/// The one ask a Tab on an unmatched `!` prefix queues, and the id it minted. Exactly one: the whole
/// point of the cache is that a Tab asks once, so taking the first and ignoring the rest would be
/// blind to the defect it exists to catch.
fn the_one_ask(a: &mut App) -> (String, String) {
    let actions = a.take_actions();
    assert_eq!(actions.len(), 1, "exactly one action: {actions:?}");
    match actions.into_iter().next().expect("one") {
        Action::SuggestShell {
            prefix,
            client_request_id,
        } => (prefix, client_request_id),
        other => panic!("not a SuggestShell: {other:?}"),
    }
}

/// The daemon's answer to an ask, the way it arrives on the pump.
fn model_answers(a: &mut App, id: &str, prefix: &str, lines: &[&str]) {
    a.apply(ServerFrame::ShellSuggestions {
        client_request_id: id.into(),
        prefix: prefix.into(),
        lines: lines.iter().map(|l| l.to_string()).collect(),
    });
}

fn env(seq: u64, event: SessionEvent) -> letibot_sessionlog::event::Envelope {
    env_at(seq, 0, event)
}

/// An envelope with a `ts`. The elapsed times a card shows come from the
/// log's own clock, so a test that wants one has to supply it.
fn env_at(seq: u64, ts: u64, event: SessionEvent) -> letibot_sessionlog::event::Envelope {
    letibot_sessionlog::event::Envelope {
        session_id: "s".into(),
        seq,
        ts,
        event,
    }
}

/// A finished edit call carrying both sides of a small change.
fn edit_row(edit: Option<letibot_sessionlog::event::ToolEdit>) -> CallRow {
    CallRow {
        call_id: "c1".into(),
        name: "edit".into(),
        target: "a.rs".into(),
        state: CallState::Finished {
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 64,
            full_bytes: 64,
            spill: None,
            edits: edit.into_iter().collect(),
        },
        started_ms: 1_000,
        started_at: 0,
        ended_ms: 2_000,
        note: None,
        decision: None,
        holds: None,
    }
}

/// Flip the diff view the way the operator does now: the config pane's
/// first row. `/diff` is gone - one place to change a setting, not two.
fn flip_diff_view(a: &mut App) {
    let was = a.is_open(Surface::Config);
    a.push_surface(Surface::Config);
    a.config_sel = 0;
    a.key(Key::Enter);
    if !was {
        a.close_surface(Surface::Config);
    }
}

fn edit_excerpt() -> letibot_sessionlog::event::ToolEdit {
    letibot_sessionlog::event::ToolEdit {
        path: "a.rs".into(),
        created: false,
        before_start: 1,
        after_start: 1,
        before_lines: 2,
        after_lines: 3,
        truncated: false,
        before: "fn a() {}\n".into(),
        after: "fn a() {\n    x();\n}\n".into(),
        note: String::new(),
    }
}

fn plain_cfg(width: usize) -> RenderConfig {
    RenderConfig {
        width,
        color: false,
        ..Default::default()
    }
}

/// A real PNG, `w`×`h` - `letibot_transcript::testing`'s, because a fixture that only *looks*
/// like an image is what let a 33-byte header be stored as a picture and wedge a session. A test
/// that needs the bytes that are NOT a picture asks for `png_header_only` by name.
fn png_header(w: u32, h: u32) -> Vec<u8> {
    letibot_transcript::testing::png(w, h)
}

fn placeholders(screen: &[String]) -> usize {
    screen.iter().filter(|l| l.contains('\u{10EEEE}')).count()
}

/// The same row, with the name the caller stated. The slug is the agent's own intent and
/// arrives on the wire beside the command; nothing derives one.
fn named_job(
    id: &str,
    slug: &str,
    command: &str,
    running: bool,
) -> letibot_sessionlog::protocol::JobEntry {
    letibot_sessionlog::protocol::JobEntry {
        slug: slug.into(),
        ..daemon_job(id, command, running)
    }
}

/// The daemon's answer to `ListJobs`, which is the only way a row gets here.
fn daemon_job(id: &str, command: &str, running: bool) -> letibot_sessionlog::protocol::JobEntry {
    letibot_sessionlog::protocol::JobEntry {
        id: id.into(),
        command: command.into(),
        // Unnamed by default, which is the row every one of these tests was written
        // against; `named_job` is the one that states a name.
        slug: String::new(),
        child: String::new(),
        how: "asked".into(),
        state: if running {
            "running".into()
        } else {
            "exited 0".into()
        },
        running,
        never_ran: false,
        redirect: None,
        produced: 155,
        // A job with no cgroup says nothing rather than guessing: the pane draws what it is told.
        cgroup: String::new(),
        elapsed_ms: 14_600,
    }
}

fn jobs_frame(session_id: &str, jobs: Vec<letibot_sessionlog::protocol::JobEntry>) -> ServerFrame {
    ServerFrame::Jobs {
        seq: 0,
        monitors: Vec::new(),
        session_id: session_id.into(),
        jobs,
    }
}

// ---- the starter todos: leticl's `todo_template`, copied ----

/// A head seated in `workspace`, its prefs in `dir`, and a template written to
/// `dir/todo-template.md`. The workspace rides the Hello itself, because the seed's gate reads it at
/// the attach, where the arm has just set it.
fn seeded_head(dir: &std::path::Path, template: &str, workspace: &str) -> App {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("todo-template.md"), template).unwrap();
    let mut a = app();
    a.prefs_path = Some(dir.join("head.toml"));
    a.load_prefs();
    a.todo_template = crate::prefs::TodoTemplate::Default;
    let snap = Hub::new("s1").snapshot();
    a.apply(ServerFrame::Hello {
        protocol_version: letibot_sessionlog::protocol::PROTOCOL_VERSION,
        session_id: "s1".into(),
        head_id: "h1".into(),
        dropped: 0,
        snapshot: Some(Box::new(snap)),
        resumed_from: None,
        scrubbed: Default::default(),
        wiring: SessionWiring {
            model: String::new(),
            dialect: String::new(),
            endpoint: String::new(),
            workspace: workspace.into(),
        },
        sessions: Vec::new(),
    });
    a
}

// ===== The queues pane =====
//
// The HEAD's half of the queues, drawn from the daemon's one snapshot; a `QueueMoved` asks for it again.

/// One review row, as the snapshot carries it.
fn queue_review_row(id: &str, state: &str) -> letibot_sessionlog::event::QueueReview {
    letibot_sessionlog::event::QueueReview {
        id: id.into(),
        repository: "/home/dead/Projects/letibot/letibot".into(),
        target: "main".into(),
        kind: "branch".into(),
        session_id: "s1".into(),
        branch: format!("agent/{id}"),
        state: state.into(),
        head_sha: "abc1234567890".into(),
        evidence: format!("{id} is {state}"),
        brief: "make the widget blue".into(),
        created_ms: 1_000,
        state_ms: 2_000,
        ..Default::default()
    }
}

/// One merge row, as the snapshot carries it.
fn queue_merge_row(id: &str, state: &str) -> letibot_sessionlog::event::QueueMerge {
    letibot_sessionlog::event::QueueMerge {
        id: id.into(),
        review_id: id.trim_start_matches("m-").into(),
        repository: "/home/dead/Projects/letibot/letibot".into(),
        target: "main".into(),
        branch: format!("agent/{}", id.trim_start_matches("m-")),
        state: state.into(),
        approved_sha: "abc1234567890".into(),
        approved_by: "reviewer:sub-1".into(),
        evidence: format!("{id} is {state}"),
        created_ms: 1_000,
        state_ms: 2_000,
        ..Default::default()
    }
}

/// One gate step, as the landing records it.
fn gate_step(
    command: &str,
    outcome: letibot_sessionlog::event::MergeGateOutcome,
    output: &str,
    elapsed_ms: u64,
) -> letibot_sessionlog::event::MergeGateStep {
    letibot_sessionlog::event::MergeGateStep {
        command: command.into(),
        outcome,
        output: output.into(),
        started_ms: 1_000,
        elapsed_ms,
    }
}

/// A snapshot, read at `at_ms`.
fn queues(
    reviews: Vec<letibot_sessionlog::event::QueueReview>,
    merges: Vec<letibot_sessionlog::event::QueueMerge>,
) -> letibot_sessionlog::event::QueueSnapshot {
    letibot_sessionlog::event::QueueSnapshot {
        at_ms: 62_000,
        reviews,
        merges,
        leases: vec![letibot_sessionlog::event::QueueLeaseView {
            repository: "/home/dead/Projects/letibot/letibot".into(),
            owner: "lab/4242/1".into(),
            pid: 4242,
            host: "lab".into(),
            build: "harnessd 0.3.0".into(),
            heartbeat_ms: 60_000,
            acquired_ms: 1_000,
        }],
        ..Default::default()
    }
}

fn queue_frame(snapshot: letibot_sessionlog::event::QueueSnapshot) -> ServerFrame {
    ServerFrame::Queues { snapshot }
}

/// What `data/<name>` holds, or - under `LETIBOT_BLESS` - whatever is drawn now, written down.
pub(crate) fn golden(name: &str, now: String) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/app/tests/data")
        .join(name);
    if std::env::var("LETIBOT_BLESS").is_ok() {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the data dir");
        std::fs::write(&path, &now).expect("write the picture");
        return now;
    }
    std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e} — regenerate it with LETIBOT_BLESS=1",
            path.display()
        )
    })
}

mod alarms;
mod archive;
mod askaway;
mod askedcard;
mod asks;
mod attention;
mod background;
mod bang_run;
mod bash_grammar;
mod bindings;
mod board_question;
mod bottom;
mod card_at_live_end;
mod card_field;
mod card_wait;
mod cardclick;
mod cardkeys;
mod cards;
mod chat_plugin;
mod chip_thumbs;
mod cite;
mod clickables;
mod command_layer;
mod commands;
mod compaction_switch;
mod composer;
mod decisions;
mod detected;
mod diagnostics;
mod diagram_sel;
mod diffbudget;
mod diffcard;
mod draft;
mod drawio;
mod editor;
mod elided;
mod feedback;
mod filter;
mod find;
mod fork_card;
mod ghlinks;
mod glass;
mod header_ctx;
mod header_fit;
mod header_rate;
mod hint_fit;
mod hits;
mod host_build;
mod host_warm;
mod inline_code;
mod jobcard;
mod jobs;
mod kept_endings;
mod keysaid;
mod limit_notice;
mod link_chat;
mod linkclick;
mod links_plugin;
mod listen;
mod livecall;
mod markerclick;
mod markerexpand;
mod markerorder;
mod mdpreview;
mod media;
mod mermaid;
mod misc;
mod model_card;
mod monitors;
mod notes;
mod one_line_walls;
mod oneliners;
mod onevent;
mod pane;
mod panes_ux;
mod paste;
mod payloadwindow;
mod pdf;
mod pendingrow;
mod picture_viewer;
mod pictures;
mod plugin_pane;
mod plugin_trust;
mod price;
mod priority_mark;
mod proposal;
mod queue;
mod queue_fuel;
mod queue_plugin;
mod queue_rows;
mod queue_ux;
mod quick_ask;
mod reach;
mod redcard;
mod reflow;
mod reflow_shot;
mod render;
mod repos;
mod reseatcard;
mod restartcard;
mod retry_status;
mod retryrow;
mod reviewcard;
mod roomrecord;
mod rooms;
mod rooms_compose;
mod rooms_nav;
mod rooms_presence;
mod rooms_push;
mod rooms_render;
mod runningrow;
mod same_presentation;
mod screen;
mod scroll;
mod seat_board;
mod seat_job;
mod seat_job_fit;
mod seat_job_shots;
mod seat_job_sweep_shots;
mod session;
mod session_search;
mod sessions_feed;
mod sessions_list;
mod sessions_override;
mod sessions_scale;
mod sessions_way_out;
mod settings;
mod sidebar;
mod skills;
mod slugs;
mod standing;
mod statusrow;
mod stop_line;
mod stream_pace;
mod subagents;
mod summary;
mod surfaces;
mod taskcard;
mod terminal_visible;
mod thinkhover;
mod thinkindent;
mod thinkpreview;
mod thinkrail;
mod todo_layer;
mod todos;
mod tools;
mod toolspanel;
mod transcript;
mod tree;
mod turn;
mod us1224_shots;
mod waitlink;
mod window;

#[cfg(test)]
mod shots;
