//! `letibot --continue claude-<id>`: one Claude Code conversation becomes a letibot session on the
//! Claude engine. The open imports the transcript so a head shows the history, the turns resume
//! the same Claude Code id so the model keeps its own context, and the second continue reopens
//! that session instead of importing again. The fixture's fake `claude` answers; no real Claude.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::Engine;
use letibot_tools::mode::Mode;

/// A Claude Code id no other test of this process uses: a process is kept by its session's id.
fn conversation() -> String {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{:08x}-b550-4aa0-aa11-1c2673df88e8", 0xe903_20f4 + n)
}

fn transcript(own: &OwnBox, id: &str) -> std::path::PathBuf {
    let projects = own.workspace().join("home/.claude/projects");
    let project = projects.join("-mac-build");
    std::fs::create_dir_all(&project).expect("Claude Code's project directory");
    let cwd = own.workspace().display().to_string();
    let lines = [
        format!(
            r#"{{"type":"user","uuid":"u1","parentUuid":null,"sessionId":"{id}","timestamp":"2026-12-26T10:00:00.000Z","cwd":"{cwd}","origin":{{"kind":"human"}},"promptSource":"typed","message":{{"role":"user","content":"MAC-HISTORY-QUESTION"}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","uuid":"a1","parentUuid":"u1","sessionId":"{id}","timestamp":"2026-12-26T10:00:05.000Z","message":{{"model":"claude-opus-5-5","id":"msg_1","role":"assistant","content":[{{"type":"text","text":"MAC-HISTORY-ANSWER"}}]}}}}"#
        ),
    ];
    std::fs::write(project.join(format!("{id}.jsonl")), lines.join("\n") + "\n")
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
    let id = conversation();
    let projects = transcript(&own, &id);
    own.env().set("CLAUDE_PROJECTS_DIR", &projects);
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("an empty store");

    // First time: a prefix names the conversation, and nothing holds it yet.
    let first = continue_target(&cfg, &format!("claude-{}", &id[..8]));
    assert!(first.fresh, "{first:?}");
    assert_eq!(first.id, format!("claude-{id}"));
    cfg.session_id = first.id.clone();

    let mut h = open(&cfg);
    assert_eq!(
        said(&h, "MAC-HISTORY-QUESTION"),
        1,
        "the history is imported"
    );
    assert_eq!(said(&h, "MAC-HISTORY-ANSWER"), 1, "{:?}", h.items());
    assert_eq!(h.config().engine, Engine::Claude);
    assert_eq!(h.config().claude.session.as_deref(), Some(id.as_str()));
    turn(&mut h, "carry on from the mac");
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude ran");
    // The operator's own transcript is resumed by its path: its id is not in letibot's directory.
    let by_path = format!(
        "--resume {}",
        projects.join(format!("-mac-build/{id}.jsonl")).display()
    );
    assert!(argv.contains(&by_path), "the same conversation: {argv}");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("claude was told");
    assert!(
        !stdin.contains("MAC-HISTORY-QUESTION"),
        "Claude Code holds its own history, so none is carried: {stdin}"
    );
    drop(h);
    crate::harness::claude_turn::release(&cfg.session_id);

    // Second time, by the `cc-` spelling: the session that holds it is reopened.
    let again = continue_target(&cfg, &format!("cc-{id}"));
    assert_eq!((again.id.as_str(), again.fresh), (first.id.as_str(), false));
    let mut h = open(&cfg);
    let _ = h.restore_provider_choice();
    assert_eq!(
        said(&h, "MAC-HISTORY-QUESTION"),
        1,
        "imported once, not twice"
    );
    assert_eq!(h.config().engine, Engine::Claude, "the engine comes back");
    assert_eq!(h.config().claude.session.as_deref(), Some(id.as_str()));
    turn(&mut h, "still there?");
    let argv = std::fs::read_to_string(bin.join("argv")).expect("claude ran");
    assert_eq!(
        argv.lines().filter(|l| l.contains(&by_path)).count(),
        2,
        "{argv}"
    );
    drop(h);
    // The next test continues the same id and must start its own process, not write to this one.
    crate::harness::claude_turn::release(&cfg.session_id);
    drop(own);
}

/// A Claude Code transcript of `rows` exchanges, each answer `pad` bytes long.
fn big_transcript(own: &OwnBox, id: &str, rows: usize, pad: usize) -> std::path::PathBuf {
    use std::io::Write;
    let projects = own.workspace().join("home/.claude/projects");
    let project = projects.join("-mac-build");
    std::fs::create_dir_all(&project).expect("Claude Code's project directory");
    let cwd = own.workspace().display().to_string();
    let file = std::fs::File::create(project.join(format!("{id}.jsonl"))).expect("the transcript");
    let mut w = std::io::BufWriter::new(file);
    let body = "x".repeat(pad);
    let mut parent = String::from("null");
    for n in 0..rows {
        writeln!(
            w,
            r#"{{"type":"user","uuid":"u{n}","parentUuid":{parent},"sessionId":"{id}","timestamp":"2026-12-26T10:00:00.000Z","cwd":"{cwd}","origin":{{"kind":"human"}},"promptSource":"typed","message":{{"role":"user","content":"QUESTION-{n}"}}}}"#
        )
        .expect("a line");
        writeln!(
            w,
            r#"{{"type":"assistant","uuid":"a{n}","parentUuid":"u{n}","sessionId":"{id}","timestamp":"2026-12-26T10:00:05.000Z","message":{{"model":"claude-opus-5-5","id":"msg_{n}","role":"assistant","content":[{{"type":"text","text":"ANSWER-{n} {body}"}}]}}}}"#
        )
        .expect("a line");
        parent = format!("\"a{n}\"");
    }
    w.flush().expect("written");
    projects
}

/// Claude Code keeps the context of a continued conversation and letibot never sends its copy: a
/// transcript far past letibot's window runs its turn on Claude Code with no fold, no rolling
/// record and no keep-warm on letibot's door.
#[test]
fn a_continued_claude_conversation_past_the_window_runs_its_turn_without_compacting() {
    let (mut own, bin) = a_box_with_claude("continue-no-fold");
    let id = conversation();
    let projects = big_transcript(&own, &id, 200, 2_000);
    own.env().set("CLAUDE_PROJECTS_DIR", &projects);
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    // Nothing listens here: a fold that ran would fail, never reach a model.
    cfg.endpoint = letibot_turn::Endpoint::new("127.0.0.1", 1);
    cfg.context_window = Some(8_192);
    cfg.session_id = format!("claude-{id}");
    // The switch says on for every door, both ways it can: the engine still rolls nothing.
    let letibot_dir = own
        .providers()
        .parent()
        .expect("the config dir")
        .to_path_buf();
    std::fs::write(
        letibot_dir.join("leticode.toml"),
        "[rolling_compaction]\ndefault = true\n",
    )
    .expect("leticode.toml");
    own.env().set("LETIBOT_ROLLING_COMPACTION", "1");
    let hub = letibot_sessionlog::Hub::new(&cfg.session_id);
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");
    assert_eq!(h.config().engine, Engine::Claude);
    let before = h.items().len();
    assert!(before >= 400, "the history is imported: {before}");

    assert!(!h.compact_if_at_the_wall(), "no fold on the claude engine");
    assert!(h.compact().is_err(), "`/compact` is Claude Code's here");
    assert!(
        !h.rolling_compaction_now(),
        "the switch is on and nothing rolls"
    );
    h.rolling_force(true);
    assert!(!h.rolling_due(), "no rolling records either");
    assert!(matches!(
        h.keep_warm_check(),
        crate::harness::warm::CacheGap::Nothing
    ));

    h.submit_operator("carry on from the mac")
        .expect("the fake answers the turn");
    let stdin = std::fs::read_to_string(bin.join("stdin")).expect("claude was told");
    assert!(stdin.contains("carry on from the mac"), "{stdin}");
    let folds: Vec<String> = hub
        .retained()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::CompactionProgress { half, halves, .. } => {
                Some(format!("progress {half}/{halves}"))
            }
            SessionEvent::Warning { code, .. } if code == "compacting" || code == "compacted" => {
                Some(code)
            }
            _ => None,
        })
        .collect();
    assert!(folds.is_empty(), "nothing compacted: {folds:?}");
    assert!(
        h.items().iter().any(|i| matches!(i,
            TranscriptItem::Assistant { text, .. } if text.contains("ANSWER-0 "))),
        "the oldest row is still the session's"
    );
    drop(h);
    drop(own);
}

/// `letibot --forget claude-<id>`: the import's session goes, the transcript stays byte for byte,
/// and the next continue imports it again. A session a daemon holds open is refused.
#[test]
fn forgetting_an_import_removes_its_session_and_the_next_continue_imports_again() {
    let (mut own, _bin) = a_box_with_claude("forget");
    let id = conversation();
    let projects = transcript(&own, &id);
    own.env().set("CLAUDE_PROJECTS_DIR", &projects);
    let file = projects.join(format!("-mac-build/{id}.jsonl"));
    let before = std::fs::read(&file).expect("the transcript");
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("an empty store");
    cfg.session_id = continue_target(&cfg, &format!("claude-{}", &id[..8])).id;

    let h = open(&cfg);
    assert_eq!(said(&h, "MAC-HISTORY-QUESTION"), 1);
    let live = crate::cli::forget_foreign(&cfg, &format!("claude-{}", &id[..4]), true).unwrap_err();
    assert!(live.contains("open in a daemon"), "{live}");
    drop(h);
    crate::harness::claude_turn::release(&cfg.session_id);

    let unasked = crate::cli::forget_foreign(&cfg, &format!("cc-{}", &id[..4]), false).unwrap_err();
    assert!(unasked.contains("--yes"), "{unasked}");
    crate::cli::forget_foreign(&cfg, &format!("cc-{}", &id[..4]), true).expect("forgotten");
    let store = letibot_tokencore::Store::open(cfg.store.as_ref().unwrap()).expect("the store");
    assert!(
        store.session(&cfg.session_id).unwrap().is_none(),
        "the session is gone"
    );
    drop(store);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        before,
        "the transcript is untouched"
    );
    assert!(
        crate::cli::forget_foreign(&cfg, &format!("claude-{}", &id[..4]), true)
            .unwrap_err()
            .contains("nothing to forget")
    );

    let again = continue_target(&cfg, &format!("claude-{}", &id[..8]));
    assert!(again.fresh, "nothing holds it now: {again:?}");
    let h = open(&cfg);
    assert_eq!(said(&h, "MAC-HISTORY-QUESTION"), 1, "imported again, once");
    assert_eq!(h.config().engine, Engine::Claude);
    drop(h);
    drop(own);
}

/// The fake CLI a session kept goes with the box, whatever the test forgot to release.
#[test]
fn a_box_that_goes_takes_its_kept_claude_with_it() {
    let (own, _bin) = a_box_with_claude("kept-claude");
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.engine = Engine::Claude;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    cfg.session_id = format!("s-kept-{}", conversation());
    let mut h = open(&cfg);
    turn(&mut h, "hello");
    drop(h);
    assert!(
        crate::harness::claude_turn::kept(&cfg.session_id),
        "a session's claude is kept between turns"
    );
    drop(own);
    assert!(!crate::harness::claude_turn::kept(&cfg.session_id));
}
