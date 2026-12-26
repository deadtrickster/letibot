//! `letibot --continue claude-<id>`: one Claude Code conversation becomes a letibot session on the
//! Claude engine. The open imports the transcript so a head shows the history, the turns resume
//! the same Claude Code id so the model keeps its own context, and the second continue reopens
//! that session instead of importing again. The fixture's fake `claude` answers; no real Claude.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::Engine;
use letibot_tools::mode::Mode;

const ID: &str = "e90320f4-b550-4aa0-aa11-1c2673df88e8";

fn transcript(own: &OwnBox) -> std::path::PathBuf {
    let projects = own.workspace().join("home/.claude/projects");
    let project = projects.join("-mac-build");
    std::fs::create_dir_all(&project).expect("Claude Code's project directory");
    let cwd = own.workspace().display().to_string();
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","parentUuid":null,"sessionId":"{ID}","timestamp":"2026-12-26T10:00:00.000Z","cwd":"{cwd}","origin":{{"kind":"human"}},"promptSource":"typed","message":{{"role":"user","content":"MAC-HISTORY-QUESTION"}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","parentUuid":"u1","sessionId":"{ID}","timestamp":"2026-12-26T10:00:05.000Z","message":{{"model":"claude-opus-5-5","id":"msg_1","role":"assistant","content":[{{"type":"text","text":"MAC-HISTORY-ANSWER"}}]}}}}"#
        ),
    ];
    std::fs::write(project.join(format!("{ID}.jsonl")), lines.join("\n") + "\n")
        .expect("the transcript");
    projects
}

fn continue_target(cfg: &Config, word: &str) -> crate::cli::continue_foreign::Target {
    let Some(crate::cli::continue_foreign::Word::Claude(typed)) =
        crate::cli::continue_foreign::parse(word)
    else {
        panic!("`{word}` names a Claude Code conversation");
    };
    let dir = letibot_claude::default_projects_dir().expect("a projects dir");
    let list = letibot_claude::Source::open(&dir)
        .and_then(|s| s.sessions())
        .expect("the transcripts list");
    let stored = letibot_tokencore::Store::open(cfg.store.as_ref().expect("a store"))
        .and_then(|s| s.list_sessions())
        .expect("the store lists");
    crate::cli::continue_foreign::claude_target(&list, &stored, typed, &dir)
        .expect("the conversation is found")
}

fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    Harness::open(
        &parts,
        cfg.clone(),
        letibot_sessionlog::Hub::new(&cfg.session_id),
    )
    .expect("the session opens")
}

fn said(h: &Harness, text: &str) -> usize {
    h.items()
        .iter()
        .filter(|i| match i {
            TranscriptItem::User { parts, .. } => parts
                .iter()
                .any(|p| matches!(p, UserPart::Text { text: t } if t.contains(text))),
            TranscriptItem::Assistant { text: t, .. } => t.contains(text),
            _ => false,
        })
        .count()
}

fn turn(h: &mut Harness, words: &str) {
    h.session
        .append_items(
            &h.engine,
            &[TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text { text: words.into() }],
            }],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the words append");
    h.claude_rounds().expect("the fake answers the turn");
}

#[test]
fn continuing_a_claude_code_conversation_resumes_it_on_the_claude_engine_and_reopens_it_after() {
    let (mut own, bin) = a_box_with_claude("continue");
    let projects = transcript(&own);
    own._env.set("CLAUDE_PROJECTS_DIR", &projects);
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("an empty store");

    // First time: a prefix names the conversation, and nothing holds it yet.
    let first = continue_target(&cfg, "claude-e90320f4");
    assert!(first.fresh, "{first:?}");
    assert_eq!(first.id, format!("claude-{ID}"));
    cfg.session_id = first.id.clone();

    let mut h = open(&cfg);
    assert_eq!(
        said(&h, "MAC-HISTORY-QUESTION"),
        1,
        "the history is imported"
    );
    assert_eq!(said(&h, "MAC-HISTORY-ANSWER"), 1, "{:?}", h.items());
    assert_eq!(h.config().engine, Engine::Claude);
    assert_eq!(h.config().claude.session.as_deref(), Some(ID));
    turn(&mut h, "carry on from the mac");
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude ran");
    assert!(
        argv.contains(&format!("--resume {ID}")),
        "the same id: {argv}"
    );
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("claude was told");
    assert!(
        !stdin.contains("MAC-HISTORY-QUESTION"),
        "Claude Code holds its own history, so none is carried: {stdin}"
    );
    drop(h);
    crate::harness::claude_turn::release(&cfg.session_id);

    // Second time, by the `cc-` spelling: the session that holds it is reopened.
    let again = continue_target(&cfg, &format!("cc-{ID}"));
    assert_eq!((again.id.as_str(), again.fresh), (first.id.as_str(), false));
    let mut h = open(&cfg);
    let _ = h.restore_provider_choice();
    assert_eq!(
        said(&h, "MAC-HISTORY-QUESTION"),
        1,
        "imported once, not twice"
    );
    assert_eq!(h.config().engine, Engine::Claude, "the engine comes back");
    assert_eq!(h.config().claude.session.as_deref(), Some(ID));
    turn(&mut h, "still there?");
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude ran");
    assert_eq!(
        argv.lines()
            .filter(|l| l.contains(&format!("--resume {ID}")))
            .count(),
        2,
        "{argv}"
    );
    drop(h);
    drop(own);
}
