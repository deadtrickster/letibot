//! A turn that repeats one call over and over ends, told once and then stopped: the repeat
//! breaker in `progress::ProgressDetector`, driven through the real round loop with the canned
//! server playing a model that reads the same note every round.

use letibot_harnessd::config::Config;
use letibot_harnessd::harness::Harness;
use letibot_sessionlog::hub::Hub;
use letibot_transcript::{Speaker, TranscriptItem, UserPart};

mod support;

use support::canned;
use support::qwen::a_call_turn;

/// A directory that removes itself: a test that leaks a store per run fills the disk, and the
/// run that finds out is not this one.
struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).expect("the scratch dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn config(dir: &TempDir, session_id: &str) -> Config {
    let mut cfg = Config::for_this_box(&dir.path);
    cfg.dialect = letibot_harnessd::Dialect::Qwen;
    cfg.http_retries = 0;
    cfg.store = Some(dir.path.join("sessions.db"));
    cfg.session_id = session_id.to_string();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.vocab_gguf = support::vocab::gguf();
    cfg
}

/// The harness's own rows to the model, as their text: what a steer is, once it is stored.
fn harness_rows(h: &Harness) -> Vec<String> {
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User {
                speaker: Speaker::Agent,
                parts,
            } => Some(
                parts
                    .iter()
                    .filter_map(|p| match p {
                        UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect()
}

/// THE ONE THIS IS FOR: the same `read` every round, answering the same bytes. The model is told
/// once at the third in a row, naming the call and the count, and the fourth ends the turn with
/// the count - before the stall check's fifth, and in the breaker's own words.
#[test]
fn a_turn_that_repeats_one_call_is_told_once_and_then_stops_naming_the_count() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-repeat-breaker");
    std::fs::write(dir.path.join("NOTES.md"), "the plan, in one line\n").expect("the note");
    let mut cfg = config(&dir, "repeat-breaker");
    let parts = letibot_harnessd::Parts::load(&cfg).expect("the vocabulary must load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let call = "\n<function=read>\n<parameter=path>\nNOTES.md\n</parameter>\n</function>\n";
    // Six rounds of the same call: more than either stop needs, so the turn's end is the breaker's.
    let rounds: Vec<canned::Reply> = (0..6)
        .map(|_| canned::Reply::Frames(a_call_turn(&parts.vocab, "checking", "", call, 30)))
        .collect();
    let serv = canned::Canned::serve_replies(rounds, 6);
    cfg.endpoint = serv.endpoint.clone();

    let hub = Hub::new("repeat-breaker");
    let mut h = Harness::open(&parts, cfg, hub.clone()).expect("the session opens");
    let err = h
        .submit_operator("preload the plugins, then report")
        .expect_err("a turn that repeats one call is stopped");

    let said = err.to_string();
    assert!(
        said.contains("`read path=NOTES.md` was run 4 times in a row"),
        "the stop names the call and the count: {said}"
    );
    assert!(
        !said.contains("returned nothing new"),
        "it is the breaker's sentence and not the stall check's: {said}"
    );
    let rows = harness_rows(&h);
    let told: Vec<&String> = rows
        .iter()
        .filter(|r| r.contains("times in a row"))
        .collect();
    assert_eq!(
        told.len(),
        1,
        "told once, in the harness's voice: {rows:#?}"
    );
    assert!(
        told[0].contains("You ran `read path=NOTES.md` 3 times in a row"),
        "the steer names the call and the count at the third: {}",
        told[0]
    );
}
