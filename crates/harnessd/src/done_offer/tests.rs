use super::*;
use std::path::PathBuf;
use std::sync::Arc;

use letibot_embeddings::{Embedder, Tier};
use letibot_transcript::ToolCall;

use crate::embeddings::fixture;

/// The fixture's words are its directions, so a test is written in them: two groups as far apart as
/// the model can make two sentences.
const SUBJECT: &str = "alpha beta gamma delta";
const BRIEF: &str = "alpha beta gamma";
const ELSEWHERE: &str = "kappa lambda mu nu";

/// A directory that removes itself, for the log.
fn logs(name: &str) -> PathBuf {
    let p = letibot_testenv::temp_dir().join(format!(
        "harnessd-done-offer-{name}-{}-{}",
        std::process::id(),
        now_secs()
    ));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn a_commit() -> Vec<(PathBuf, String)> {
    subjects_of(&format!("abc1234\t{SUBJECT}\n"))
}

/// A caller's tier over the fixture's embedder: a tier holds one corpus, so a test with two
/// callers takes two of these.
fn caller(embedder: &Arc<Embedder>) -> Offers {
    Offers::new().with_tier(Some(Tier::over(Arc::clone(embedder))))
}

/// A package whose scope is already fixed on main gets the offer: a commit subject is where that
/// is written down.
#[test]
fn a_brief_a_commit_already_did_gets_the_offer() {
    let (_m, _d, embedder) = fixture::model("commit");
    let mut offers = caller(&embedder);
    assert!(offers.compose(&a_commit(), BRIEF));
    let made = offers.tail();
    assert_eq!(made.len(), 1, "{made:?}");
    let TranscriptItem::User { parts, speaker } = &made[0] else {
        panic!("an offer is a user item: {made:?}")
    };
    assert_eq!(
        speaker.clone(),
        Speaker::Agent,
        "the harness's own line, and it says so"
    );
    let UserPart::Text { text } = &parts[0] else {
        panic!("text")
    };
    assert!(
        text.contains("abc1234"),
        "the sha, so it can be checked: {text}"
    );
    assert!(
        text.contains("git show"),
        "the command that settles it: {text}"
    );
    let settled = offers.settle(&logs("commit"), "s-1", &[]).expect("settled");
    assert!(settled.commit);
    assert_eq!(settled.label, "abc1234");
}

/// And a brief that nothing in the tree has done says nothing: the line is worth reading or it is
/// not written.
#[test]
fn an_unrelated_brief_is_said_nothing() {
    let (_m, _d, embedder) = fixture::model("unrelated");
    let records = a_commit();
    let mut offers = caller(&embedder);
    assert!(!offers.compose(&records, ELSEWHERE));
    assert!(offers.tail().is_empty());
    // Under the floor, and not an empty corpus: silence here is the floor's work.
    let scored_corpus = Corpus::of_texts(&records);
    let tier = Tier::over(Arc::clone(&embedder));
    scored_corpus.fill(Some(&tier)).expect("a fill");
    // The rescaled cosine can put an unrelated brief at zero, where nothing is ranked.
    let scored = scored_corpus
        .best_with(ELSEWHERE, Some(&tier))
        .map_or(0.0, |(_, s)| s);
    assert!(scored < OFFER_FLOOR, "{scored} of 1.00 is not silence");
    // An empty brief, and a tree with no records at all.
    assert!(!offers.compose(&records, "  \n "));
    assert!(!offers.compose(&[], BRIEF));
}

/// Mode off changes nothing: no tier, no offer, an unchanged request.
#[test]
fn mode_off_composes_nothing() {
    let mut offers = Offers::new();
    assert!(!offers.compose(&a_commit(), BRIEF));
    assert!(offers.tail().is_empty());
}

/// One record is offered once per session, and the log is the memory: a restart does not say it
/// again, and another session is its own memory.
#[test]
fn a_record_already_offered_is_not_offered_again() {
    let dir = logs("once");
    let (_m, _d, embedder) = fixture::model("once");
    let records = a_commit();
    let mut offers = caller(&embedder);
    assert!(offers.compose(&records, BRIEF));
    offers.settle(&dir, "s-1", &[]);
    let logged = std::fs::read_to_string(dir.join(LOG)).expect("the log");
    assert!(
        logged.contains("\"record\":\"abc1234\"")
            && logged.contains("\"commit\":true")
            && logged.contains("\"taken\":false"),
        "{logged}"
    );
    let mut after = caller(&embedder);
    after.recall(&dir, "s-1");
    assert!(!after.compose(&records, BRIEF));
    let mut other = caller(&embedder);
    other.recall(&dir, "s-2");
    assert!(other.compose(&records, BRIEF));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A call that names the record is the take-up: checking is the whole of what the line asks for,
/// and a call about something else is not.
#[test]
fn a_call_that_names_the_record_is_the_take_up() {
    let dir = logs("taken");
    let (_m, _d, embedder) = fixture::model("taken");
    let mut offers = caller(&embedder);
    assert!(offers.compose(&a_commit(), BRIEF));
    let checking = ToolCall {
        id: "c".into(),
        name: "bash".into(),
        arguments: "{\"command\":\"git show abc1234\"}".into(),
    };
    assert!(offers.settle(&dir, "s-1", &[checking]).is_some());
    let logged = std::fs::read_to_string(dir.join(LOG)).expect("the log");
    assert!(logged.contains("\"taken\":true"), "{logged}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A log line is a sha and a subject.
#[test]
fn the_log_is_read_by_its_shape() {
    let log = "abc1234\ta subject here\n\ndeadbee\tanother subject\nnot a record\n";
    let records = subjects_of(log);
    assert_eq!(
        records,
        vec![
            (PathBuf::from("abc1234"), "a subject here".to_string()),
            (PathBuf::from("deadbee"), "another subject".to_string()),
        ]
    );
}

/// A workspace that is not a repository has no commits: an empty corpus, not a failure.
#[test]
fn a_tree_that_is_not_a_repository_has_no_commits() {
    let dir = logs("plain");
    std::fs::create_dir_all(&dir).expect("scratch");
    assert!(records(&dir.join("s-1"), &dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// One empty commit on a subject: the fixture's commits carry nothing else.
fn commit(repo: &Path, subject: &str) {
    letibot_tools::git::git(
        repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            subject,
        ],
    )
    .expect("a commit");
}

/// A repository whose `HEAD` is one commit of `subject`: what a session there is cut from.
fn a_repo(at: &Path, subject: &str) -> PathBuf {
    std::fs::create_dir_all(at).expect("scratch");
    letibot_tools::git::git(at, &["init", "-q"]).expect("init");
    commit(at, subject);
    at.to_path_buf()
}

/// A package is cut from a commit whose subject names its own brief - the TODO entry it is for,
/// committed a moment before. The base and the history under it are not the session's work, so
/// nothing is offered and no model is told its brief is already done; a commit above the cut
/// point is.
#[test]
fn the_cut_point_and_the_history_under_it_are_not_the_sessions_work() {
    let dir = logs("cut");
    let repo = a_repo(&dir.join("repo"), SUBJECT);
    let base = letibot_tools::git::head_of(&repo).expect("HEAD");
    let logs = dir.join("logs/s-cut");
    let (_m, _d, embedder) = fixture::model("cut");
    let mut offers = caller(&embedder);

    // The session's first turn: `HEAD` is the base, and the base names the brief word for word.
    let corpus = records(&logs, &repo);
    assert!(corpus.is_empty(), "the base is the cut point: {corpus:?}");
    assert!(
        !offers.compose(&corpus, BRIEF),
        "a brief its own base names is said nothing"
    );
    assert_eq!(
        std::fs::read_to_string(logs.join(CUT))
            .expect("the cut point is kept")
            .trim(),
        base,
        "and it outlives the turn"
    );

    // The session commits the work: now that commit is the corpus, and the base still is not.
    commit(&repo, SUBJECT);
    let corpus = records(&logs, &repo);
    assert_eq!(corpus.len(), 1, "{corpus:?}");
    assert_ne!(
        letibot_tools::git::rev_parse(&repo, &corpus[0].0.to_string_lossy()).as_deref(),
        Some(base.as_str()),
        "the base is never offered: {corpus:?}"
    );
    assert!(offers.compose(&corpus, BRIEF));

    // A later session in the same tree is cut where IT started, and reads only its own work.
    let later_logs = dir.join("logs/s-later");
    assert!(
        records(&later_logs, &repo).is_empty(),
        "it starts where the first session has got to, and that is not its work"
    );
    commit(&repo, ELSEWHERE);
    let later = records(&later_logs, &repo);
    assert_eq!(
        later.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>(),
        [ELSEWHERE],
        "{later:?}"
    );

    // A cut point that is no longer a commit of this repository starts again from `HEAD`.
    std::fs::write(logs.join(CUT), format!("{}\n", "0".repeat(40))).expect("a stale point");
    assert!(
        records(&logs, &repo).is_empty(),
        "nothing above a point minted now"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The offer a round took up is handed over once, for a caller that records why a session ended;
/// an offer nobody took hands over nothing.
#[test]
fn a_taken_offer_is_handed_over_once() {
    let dir = logs("took");
    let (_m, _d, embedder) = fixture::model("took");
    let mut offers = caller(&embedder);
    assert!(offers.compose(&a_commit(), BRIEF));
    let checking = ToolCall {
        id: "c".into(),
        name: "bash".into(),
        arguments: "{\"command\":\"git show abc1234\"}".into(),
    };
    assert!(offers.took().is_none(), "nothing before the round settles");
    offers.settle(&dir, "s-1", &[checking]);
    let took = offers.took().expect("the take-up is handed over");
    assert_eq!(took.label, "abc1234");
    assert!(offers.took().is_none(), "and once");
    assert!(offers.compose(&subjects_of("def5678\talpha beta gamma delta\n"), BRIEF));
    offers.settle(&dir, "s-1", &[]);
    assert!(offers.took().is_none(), "an untaken offer");
    let _ = std::fs::remove_dir_all(&dir);
}
