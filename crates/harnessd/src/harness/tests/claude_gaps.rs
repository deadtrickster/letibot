//! What a Claude Code session carries that is not plain words. The fake `claude` answers,
//! or plays a recorded stream.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::Engine;
use letibot_sessionlog::hub::{CommandKind, Reply as Answer};
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::question::QuestionAnswer;
use letibot_sessionlog::view::OpenDecision;
use letibot_tools::mode::Mode;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

type Hub = std::sync::Arc<letibot_sessionlog::Hub>;

struct Seat {
    h: Harness,
    hub: Hub,
    registry: std::sync::Arc<letibot_sessionlog::registry::Registry>,
    bin: PathBuf,
    workspace: PathBuf,
    _own: OwnBox,
}

impl Seat {
    fn new(tag: &str, mode: Mode) -> Seat {
        let (own, bin) = a_box_with_claude(tag);
        let mut cfg = Config::for_this_box(own.workspace());
        cfg.mode = mode;
        cfg.session_id = format!("s-gaps-{tag}");
        cfg.store = Some(own.workspace().join("sessions.db"));
        cfg.notes_home = Some(own.notes().to_path_buf());
        cfg.providers_file = Some(own.providers().to_path_buf());
        cfg.web_search = None;
        cfg.engine = Engine::Claude;
        let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
        let registry = letibot_sessionlog::registry::Registry::new();
        registry
            .create(cfg.session_id.clone(), "", crate::Sessions::wiring(&cfg))
            .expect("a fresh registry has no session by that name");
        let hub: Hub = registry.new_hub(cfg.session_id.clone());
        let h = Harness::open_with_registry(&parts, cfg, hub.clone(), None, None, registry.clone())
            .expect("the session opens");
        Seat {
            h,
            hub,
            registry,
            bin,
            workspace: own.workspace().to_path_buf(),
            _own: own,
        }
    }

    fn turn(&mut self, parts: Vec<UserPart>) -> Reply {
        self.h
            .session
            .append_items(
                &self.h.engine,
                &[TranscriptItem::User {
                    speaker: letibot_transcript::Speaker::Operator,
                    parts,
                }],
                &mut letibot_turn::events::NullSink,
            )
            .expect("the words append");
        self.h.claude_rounds().expect("the fake answers the turn")
    }

    fn say(&mut self, text: &str) -> Reply {
        self.turn(vec![words(text)])
    }

    /// One turn that plays `stream`, a head answering each card with the next of `answers`.
    fn play(&mut self, stream: &str, answers: Vec<Answer>) -> Vec<OpenDecision> {
        std::fs::write(self.bin.join("play"), stream).expect("the stream to play");
        let caps = Caps {
            can_decide: true,
            ..Caps::default()
        };
        let head = self.hub.attach("tui", "operator", caps, 0).head_id;
        let hub = self.hub.clone();
        let answerer = std::thread::spawn(move || {
            let mut seen: Vec<OpenDecision> = Vec::new();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            for (n, reply) in answers.into_iter().enumerate() {
                let card = loop {
                    let open = hub.snapshot().open_decisions;
                    let new = open
                        .iter()
                        .find(|d| seen.iter().all(|s| s.req_id != d.req_id));
                    if let Some(card) = new {
                        break card.clone();
                    }
                    if std::time::Instant::now() > deadline {
                        return seen;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                hub.submit(
                    &head,
                    format!("c{n}"),
                    0,
                    CommandKind::Answer {
                        req_id: card.req_id.clone(),
                        reply,
                    },
                );
                seen.push(card);
            }
            seen
        });
        let reply = self.say("FAKE-PLAY");
        assert_eq!(reply.text, "PLAYED");
        answerer.join().expect("the answering head")
    }

    /// Every line the fake was written, oldest first.
    fn written(&self) -> Vec<Value> {
        std::fs::read_to_string(self.bin.join("stdin"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("a stream-json line"))
            .collect()
    }

    fn content(&self, nth: usize) -> Vec<Value> {
        let users: Vec<Value> = self
            .written()
            .into_iter()
            .filter(|v| v["type"] == "user")
            .collect();
        users[nth]["message"]["content"]
            .as_array()
            .expect("content blocks")
            .clone()
    }

    fn answered(&self, request: &str) -> Value {
        self.written()
            .into_iter()
            .find(|v| v["type"] == "control_response" && v["response"]["request_id"] == request)
            .map(|v| v["response"]["response"].clone())
            .expect("the ask was answered")
    }
}

fn words(text: &str) -> UserPart {
    UserPart::Text { text: text.into() }
}

fn picture(media_type: &str, data_ref: &str) -> UserPart {
    UserPart::Image {
        media_type: media_type.into(),
        data_ref: data_ref.into(),
    }
}

/// `bytes` in a blob store of this test's own, by the reference a row names it with.
fn stored(at: &Path, bytes: &[u8]) -> String {
    let root = at.join("blobs");
    letibot_transcript::blob::register_root(&root);
    let put = letibot_blob::Store::open(&root)
        .put(bytes, letibot_blob::Hints::default())
        .expect("the blob is stored");
    letibot_transcript::blob::data_ref_of(&put.id)
}

/// Pictures go after the words, in order, as base64 image blocks: inline or from the blob store.
#[test]
fn pictures_reach_claude_code_as_image_blocks() {
    let mut s = Seat::new("pictures", Mode::ALLOW_ALL_HERE);
    let png = letibot_transcript::testing::png(4, 4);
    let base64 = letibot_transcript::media::encode_base64(&png);
    let blob = stored(&s.workspace, &png);
    s.turn(vec![
        words("what is this?"),
        picture("image/png", &format!("data:image/png;base64,{base64}")),
        picture("image/png", &blob),
    ]);
    let image = json!({"type": "image",
        "source": {"type": "base64", "media_type": "image/png", "data": base64}});
    assert_eq!(
        s.content(0),
        vec![
            json!({"type": "text", "text": "what is this?"}),
            image.clone(),
            image.clone()
        ]
    );
    // A picture with no words is a turn of its own, with no empty text block.
    s.turn(vec![picture("image/png", &blob)]);
    assert_eq!(s.content(1), vec![image]);
}

/// A picture Claude Code cannot take is left out, and one row says so to both the operator and the
/// model; the pictures beside it still go.
#[test]
fn a_picture_too_big_or_of_another_type_is_a_row_and_the_rest_go() {
    let mut s = Seat::new("too-big", Mode::ALLOW_ALL_HERE);
    let big = stored(&s.workspace, &vec![7u8; 21 * 1024 * 1024]);
    let small = stored(&s.workspace, &letibot_transcript::testing::png(4, 4));
    s.turn(vec![
        words("compare"),
        picture("image/png", &big),
        picture("image/tiff", &small),
        picture("image/png", &small),
    ]);
    let sent = s.content(0);
    let images = sent.iter().filter(|b| b["type"] == "image").count();
    assert_eq!(images, 1, "only the one that fits: {}", sent.len());
    let told = sent[0]["text"].as_str().expect("the context block");
    let row = "[picture 1 was not sent to Claude Code: 21.0 MiB, and it takes up to 20 MiB]\n\
               [picture 2 was not sent to Claude Code: it takes png, jpeg, gif and webp, not \
               image/tiff]";
    assert!(told.ends_with(row), "{told}");
    let rows = s.h.items();
    let shown = rows
        .iter()
        .filter(|i| matches!(i, TranscriptItem::User { parts, .. } if parts == &vec![words(row)]));
    assert_eq!(shown.count(), 1, "the row is the transcript's too");
}

/// Every question of the set is a card, a multiple choice says it is one, and the answers go back
/// under each question's text, several labels joined as Claude Code reads them.
#[test]
fn every_question_of_a_set_is_asked_and_answered() {
    let mut s = Seat::new("questions", Mode::ALLOW_ALL_HERE);
    let cards = s.play(
        include_str!("../../claude_engine/fixtures/ask-two-questions.jsonl"),
        vec![
            Answer::Question(QuestionAnswer::choosing(1)),
            Answer::Question(QuestionAnswer::free("Lint, fmt")),
        ],
    );
    let asked: Vec<(&str, usize)> = cards
        .iter()
        .map(|c| (c.summary.as_str(), c.choices.len()))
        .collect();
    assert_eq!(
        asked,
        vec![
            ("Which db? (question 1 of 2)", 2),
            (
                "Which checks? (question 2 of 2; pick any: one row, or type several separated by \
                 commas)",
                3
            ),
        ]
    );
    let answer = s.answered("req-q");
    assert_eq!(answer["behavior"], "allow");
    assert_eq!(
        answer["updatedInput"]["answers"],
        json!({"Which db?": "postgres", "Which checks?": "lint, fmt"})
    );
    assert_eq!(
        answer["updatedInput"]["questions"].as_array().map(Vec::len),
        Some(2)
    );
    assert!(s.hub.snapshot().open_decisions.is_empty());
}

/// An edit's card draws the change it asks about, from the file as it is now.
#[test]
fn an_edit_card_shows_the_diff() {
    let mut s = Seat::new("edit", Mode::ALWAYS_ASK);
    std::fs::write(s.workspace.join("notes.txt"), "one\ntwo\nthree\n").expect("the file");
    let cards = s.play(
        include_str!("../../claude_engine/fixtures/ask-edit.jsonl"),
        vec![Answer::Permission {
            option_id: "allow_once".into(),
            pattern: None,
            note: None,
            bounded: false,
        }],
    );
    let edits = &cards[0].edits;
    assert_eq!(edits.len(), 1, "{:?}", cards[0]);
    assert_eq!(edits[0].path, "notes.txt");
    assert_eq!(edits[0].before, "one\ntwo\nthree");
    assert_eq!(edits[0].after, "one\nTWO\nthree");
    assert_eq!(edits[0].note, "");
}

/// Claude Code leaves plan mode by itself once its plan is approved. The session's point is still
/// read-only, so the next turn puts it back.
#[test]
fn an_approved_plan_does_not_leave_a_read_only_session_writing() {
    let mut s = Seat::new("plan", Mode::READ_ONLY);
    let cards = s.play(
        include_str!("../../claude_engine/fixtures/plan-approved.jsonl"),
        vec![Answer::Question(QuestionAnswer::choosing(0))],
    );
    assert_eq!(cards.len(), 1);
    assert_eq!(s.answered("req-p")["behavior"], "allow");
    s.say("and now?");
    let modes: Vec<Value> = s
        .written()
        .into_iter()
        .filter(|v| v["request"]["subtype"] == "set_permission_mode")
        .map(|v| v["request"]["mode"].clone())
        .collect();
    assert_eq!(modes, vec![json!("plan")]);
}

/// `/effort` on this engine takes Claude Code's own levels and reaches it as `--effort` on the next
/// turn; the settings row offers the levels, and a word outside them changes nothing.
#[test]
fn the_effort_is_claude_codes_own_and_reaches_its_launch() {
    let mut s = Seat::new("effort", Mode::ALLOW_ALL_HERE);
    s.say("first");
    let set = s.h.set_effort(Some("xhigh"));
    assert!(set.ok, "{:?}", set.lines);
    s.say("second");
    s.say("third");
    let argv = std::fs::read_to_string(s.bin.join("argv")).expect("the fake logged its argv");
    let starts: Vec<&str> = argv
        .lines()
        .filter(|l| l.contains("--session-id"))
        .collect();
    assert_eq!(starts.len(), 2, "one restart, not one per turn: {argv}");
    assert!(!starts[0].contains("--effort"), "{argv}");
    assert!(starts[1].contains("--effort xhigh"), "{argv}");
    let row = s
        .registry
        .settings(&s.h.cfg.session_id)
        .into_iter()
        .find(|r| r.key == "effort")
        .expect("the effort row");
    assert_eq!(row.value, "xhigh");
    assert_eq!(
        row.choices,
        ["default", "low", "medium", "high", "xhigh", "max"]
    );
    let refused = s.h.set_effort(Some("off"));
    assert!(!refused.ok, "{:?}", refused.lines);
    assert!(refused.lines[0].contains("xhigh"), "{:?}", refused.lines);
    assert!(s.h.set_effort(Some("default")).ok);
    s.say("fourth");
    let argv = std::fs::read_to_string(s.bin.join("argv")).expect("the fake logged its argv");
    assert!(!argv.lines().last().unwrap_or("").contains("--effort"));
}

const QUEUED_WORDS: &str = include_str!("../../claude_engine/fixtures/queued-words.jsonl");

/// Whether Claude Code has a line no turn read, once the reader has had time to take it.
fn left_unread(s: &Seat) -> bool {
    std::thread::sleep(std::time::Duration::from_millis(300));
    s.h.claude_has_unread()
}

/// Words said mid-turn are answered after a `result` of their own, with no `idle` between: one
/// turn, which counts both, and which leaves no line behind to ring a wake.
#[test]
fn a_turn_ends_when_claude_code_says_it_is_idle() {
    let mut s = Seat::new("idle", Mode::ALLOW_ALL_HERE);
    std::fs::write(s.bin.join("play"), QUEUED_WORDS).expect("the stream to play");
    let reply = s.say("FAKE-PLAY");
    assert_eq!(reply.text, "SECOND");
    assert_eq!(reply.metrics.len(), 1);
    assert_eq!(reply.metrics[0].predicted_tokens, 535 + 6);
    assert_eq!(reply.metrics[0].lifetime_cost_micros_usd, Some(814));
    assert!(!left_unread(&s));
    let asked = std::fs::read_to_string(s.bin.join("state-events")).expect("the fake's env");
    assert_eq!(asked, "1\n");
}

/// Claude Code is not idle while a background agent runs. The turn ends all the same, and what the
/// agent brings is a turn of its own.
#[test]
fn a_background_agent_does_not_hold_the_turn_open() {
    let mut s = Seat::new("agent", Mode::ALLOW_ALL_HERE);
    let stream = include_str!("../../claude_engine/fixtures/agent-holds-idle.jsonl");
    std::fs::write(s.bin.join("play"), stream).expect("the stream to play");
    // Lets the agent finish if the turn does wait for it, so that is a failure and not a hang.
    let release = s.bin.join("release");
    let late = release.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(8));
        let _ = std::fs::write(late, "");
    });
    assert_eq!(s.say("FAKE-PLAY").text, "STARTED");
    assert!(!release.exists(), "the turn waited for the agent");
    std::fs::write(&release, "").expect("the agent finishes");
    let woken = s.h.claude_wake().expect("the wake runs");
    assert_eq!(woken.map(|r| r.text).as_deref(), Some("SEEN"));
    assert!(!left_unread(&s));
}

/// A stop ends the turn it was pressed in; the words queued behind it are the next one.
#[test]
fn a_stopped_turn_does_not_run_on_into_the_queued_words() {
    let mut s = Seat::new("stop", Mode::ALLOW_ALL_HERE);
    let stream = QUEUED_WORDS.replacen(
        "{\"type\":\"result\",\"subtype\":\"success\"",
        "FAKE-READ\n{\"type\":\"result\",\"subtype\":\"error_during_execution\"",
        1,
    );
    assert!(stream.contains("FAKE-READ"));
    std::fs::write(s.bin.join("play"), stream).expect("the stream to play");
    let head = s.hub.attach("tui", "operator", Caps::default(), 0).head_id;
    let kind = CommandKind::Interrupt {
        reason: "esc".into(),
        by: letibot_sessionlog::stop::StopCause::Person,
    };
    s.hub.submit(&head, "stop", 0, kind);
    let reply = s.say("FAKE-PLAY");
    assert_eq!(reply.text, "FIRST");
    assert_eq!(
        reply.metrics[0].finish_reason,
        letibot_turn::FinishReason::Aborted
    );
    let woken = s.h.claude_wake().expect("the wake runs");
    assert_eq!(woken.map(|r| r.text).as_deref(), Some("SECOND"));
}
