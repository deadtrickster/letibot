//! A permission card whose every construct only READS offers the DIRECTORY rather than the
//! command: `grant read of <dir>` binds it into the session's view read-only, so the next `ls`,
//! `cat` or `read` under it is not a question. A card with a write or an exec in it offers no such
//! rung, and neither does one whose reads meet only at the home.

use super::*;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use crate::grant_ledger::Kept;
use crate::runtime::ViewGrant;
use crate::view::{ViewAccess, ViewGrants};

/// The person, answering one named rung and keeping every ladder they were shown: "no rung" is the
/// claim half of these tests make, and it cannot be read off an answer.
struct Person {
    answer: &'static str,
    asks: Arc<AtomicU32>,
    ladders: Arc<Mutex<Vec<Vec<DecisionOption>>>>,
}

impl Person {
    fn new(answer: &'static str) -> Person {
        Person {
            answer,
            asks: Arc::new(AtomicU32::new(0)),
            ladders: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn asks(&self) -> u32 {
        self.asks.load(Ordering::SeqCst)
    }
}

impl Adjudicator for Person {
    fn decide(&self, req: &AdjudicationRequest) -> AdjudicationDecision {
        self.asks.fetch_add(1, Ordering::SeqCst);
        self.ladders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req.options.clone());
        AdjudicationDecision::selected(req, self.answer, "human:test", "one directory")
    }

    fn describe(&self) -> String {
        "asked at the head: a test".into()
    }
}

/// A ledger in memory, the row a view grant is and the generation a revoke moves.
#[derive(Default)]
struct Rows {
    rows: Mutex<Vec<crate::grant_ledger::Stored>>,
}

impl Rows {
    fn kept(&self) -> Vec<(PathBuf, bool)> {
        self.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|r| match &r.kept {
                Kept::View { path, writable } => Some((path.clone(), *writable)),
                _ => None,
            })
            .collect()
    }
}

impl crate::grant_ledger::GrantLedger for Rows {
    fn keep(
        &self,
        scope: &crate::grant_ledger::Scope,
        kept: &Kept,
        why: &str,
        by: &str,
    ) -> Result<(), String> {
        let mut rows = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        let id = rows.len() as i64 + 1;
        rows.push(crate::grant_ledger::Stored {
            id,
            scope: scope.clone(),
            kept: kept.clone(),
            why: why.into(),
            by: by.into(),
        });
        Ok(())
    }

    fn load(
        &self,
        scope: &crate::grant_ledger::Scope,
    ) -> Result<Vec<crate::grant_ledger::Stored>, String> {
        Ok(self
            .rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|r| &r.scope == scope)
            .cloned()
            .collect())
    }

    fn clear(&self, scope: &crate::grant_ledger::Scope, _kind: &str) -> Result<usize, String> {
        let mut rows = self.rows.lock().unwrap_or_else(|e| e.into_inner());
        let before = rows.len();
        rows.retain(|r| r.scope != *scope);
        Ok(before - rows.len())
    }

    fn generation(&self) -> Result<String, String> {
        Ok(self.rows.lock().unwrap().len().to_string())
    }
}

/// A machine in a directory: an operator's home with a log directory in it, a workspace, and the
/// ledger the gate keeps its answers in. Removed by the test that built it.
struct World {
    dir: PathBuf,
    home: PathBuf,
    work: PathBuf,
    ledger: Arc<Rows>,
}

impl World {
    fn new(tag: &str) -> World {
        let dir =
            std::env::temp_dir().join(format!("letibot-readgrant-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let work = dir.join("work");
        let logs = home.join("Library/Logs/letibot");
        std::fs::create_dir_all(&logs).expect("the log directory");
        std::fs::create_dir_all(&work).expect("a workspace");
        std::fs::write(logs.join("run.log"), "one line\n").expect("a log file");
        World {
            dir,
            home,
            work,
            ledger: Arc::new(Rows::default()),
        }
    }

    /// The directory the reads name: `~/Library/Logs/letibot`.
    fn logs(&self) -> PathBuf {
        self.home.join("Library/Logs/letibot")
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A `bash` call in this world.
fn shell<'a>(args: &'a Value, work: &'a str) -> GateCall<'a> {
    GateCall {
        name: "bash",
        access: Access::Exec,
        args,
        turn_id: "t1",
        call_id: "c1",
        workspace: work,
        target_exists: None,
        scripts: &[],
        preview: &[],
    }
}

/// One session's gate over this machine and one tree's view record. The point is a PERSON's:
/// automode never reaches a card here, because a world built under `$TMPDIR` has every effect
/// landing in what the session owns and step 4b admits those without asking anybody.
fn gate(w: &World, person: &Person) -> (AdjudicatedGate, Arc<ViewGrants>) {
    gate_over(w, person, &w.work)
}

/// [`gate`] with the session's workspace spelled as `workspace`: a placement gives the checkout two
/// names, and which one the session is opened at is what decides whether layer A can place a path.
fn gate_over(
    w: &World,
    person: &Person,
    workspace: &std::path::Path,
) -> (AdjudicatedGate, Arc<ViewGrants>) {
    let view = Arc::new(ViewGrants::new());
    let g = AdjudicatedGate::new(Box::new(Person {
        answer: person.answer,
        asks: person.asks.clone(),
        ladders: person.ladders.clone(),
    }))
    .with_identity("s-test", "agent")
    .with_mode(crate::mode::Mode::WRITES_ALLOWED)
    .with_surroundings(crate::intent::Surroundings {
        home: Some(w.home.display().to_string()),
        workspace: Some(workspace.display().to_string()),
        shell: crate::intent::ShellTrust::Pinned {
            how: "test fixture".into(),
        },
        ..Default::default()
    })
    .with_tree_root("s-test")
    .with_view_grants(Arc::clone(&view))
    .with_grant_ledger(w.ledger.clone(), None);
    (g, view)
}

/// The operator's own words for the card: one listing and one tail, both under one log directory.
const LS_AND_TAIL: &str = "ls ~/Library/Logs/letibot && tail -n 5 ~/Library/Logs/letibot/run.log";

#[test]
fn a_read_only_command_card_offers_the_directory_the_reads_name() {
    let w = World::new("offers");
    let person = Person::new("allow_once");
    let (mut g, _view) = gate(&w, &person);
    let work = w.work.display().to_string();
    let args = json!({ "command": LS_AND_TAIL });
    let req = g.request_for(&shell(&args, &work));

    let rung = req
        .options
        .iter()
        .find(|o| o.id == "grant_read")
        .unwrap_or_else(|| panic!("the card offers the directory: {:?}", req.options));
    assert_eq!(
        rung.label, "Grant read of `…/Logs/letibot` (for the rest of the session)",
        "the operator's own wording, and the one directory the reads named"
    );
    assert_eq!(
        rung.kind,
        OptionKind::AllowSession,
        "a rung whose answer is kept for the session, as its label says"
    );
    // The card says what taking it does, because its label is one line.
    let note = req.options_note.clone().unwrap_or_default();
    assert!(note.contains("READ-ONLY"), "{note}");
    // Narrowest first: after `allow_once`, above "allow the class". No `allow_always`: a
    // compound line has no single pattern, which is the ladder's own rule and not this change's.
    assert_eq!(
        person_ladder(&req),
        vec![
            "allow_once",
            "grant_read",
            "allow_session",
            "deny",
            "deny_and_tell"
        ],
        "a directory is a smaller answer than a program"
    );
    assert_eq!(person.asks(), 0, "asking for the request raises no card");
}

/// The ladder's ids, so an order assertion reads as the card does.
fn person_ladder(req: &AdjudicationRequest) -> Vec<&str> {
    req.options.iter().map(|o| o.id.as_str()).collect()
}

#[test]
fn a_card_with_a_write_or_an_exec_in_it_offers_no_read_grant() {
    let w = World::new("write-exec");
    let person = Person::new("allow_once");
    let (mut g, _view) = gate(&w, &person);
    let work = w.work.display().to_string();
    for command in [
        // A WRITE into the very directory the read names: the reads agree, and the card is not a
        // read.
        "cat ~/Library/Logs/letibot/run.log > ~/Library/Logs/letibot/copy.log",
        // An EXEC of a program in it: `sh` on a script is `execute_code`, whoever wrote the script.
        "ls ~/Library/Logs/letibot && sh ~/Library/Logs/letibot/nightly.sh",
        // A DESTROY of one of its files.
        "rm ~/Library/Logs/letibot/run.log",
    ] {
        let args = json!({ "command": command });
        let req = g.request_for(&shell(&args, &work));
        assert!(
            !req.options.iter().any(|o| o.id == "grant_read"),
            "`{command}` offers a directory grant: {:?}",
            person_ladder(&req)
        );
        assert!(
            !req.options_note
                .clone()
                .unwrap_or_default()
                .contains("READ-ONLY"),
            "`{command}` says what a directory grant does while offering none"
        );
    }
}

#[test]
fn two_reads_that_meet_only_at_the_home_offer_no_read_grant() {
    let w = World::new("two-roots");
    let person = Person::new("allow_once");
    let (mut g, _view) = gate(&w, &person);
    let work = w.work.display().to_string();
    for command in [
        // Two roots that meet only at `/`: a grant of `/` is every question for ever.
        "ls ~/Library/Logs/letibot && cat /etc/hosts",
        // Two files whose only common directory is the home: the same argument one level down.
        "tail -n 1 ~/first.log ~/second.log",
        // One read outside the home at all, with the log directory: nothing below the home holds
        // both, so there is no root this card can name.
        "ls ~/Library/Logs/letibot && ls /Volumes",
    ] {
        let args = json!({ "command": command });
        let req = g.request_for(&shell(&args, &work));
        assert!(
            !req.options.iter().any(|o| o.id == "grant_read"),
            "`{command}` offers a directory grant: {:?}",
            person_ladder(&req)
        );
    }
    // And one read on its own still offers it: the refusal is about two roots, not about the
    // measurement being shy.
    let args = json!({ "command": "ls ~/Library/Logs/letibot" });
    let req = g.request_for(&shell(&args, &work));
    assert!(req.options.iter().any(|o| o.id == "grant_read"));
}

#[test]
fn taking_the_rung_keeps_a_read_only_grant_and_the_next_read_asks_nothing() {
    let w = World::new("taken");
    let person = Person::new("grant_read");
    let (mut g, view) = gate(&w, &person);
    let work = w.work.display().to_string();
    let args = json!({ "command": LS_AND_TAIL });
    let call = shell(&args, &work);
    assert_eq!(g.admit(&call), GateDecision::Admit);
    assert_eq!(person.asks(), 1);

    // What is kept: the tree's view grant, READ-ONLY, which is the row a later open renders as
    // `Grant::ReadOnly` and the boundary as `--ro-bind-try`.
    let logs = crate::view::key(&w.logs());
    assert_eq!(w.ledger.kept(), vec![(logs.clone(), false)]);
    // And the record the next ask reads: a file under it is covered, and no card goes up.
    assert_eq!(
        view.covers(&logs.join("run.log"), ViewAccess::Read),
        Some(false)
    );
    assert_eq!(
        g.grant_view(&logs.join("run.log"), "read", ViewAccess::Read),
        ViewGrant::Covered { writable: false },
        "a read under the granted directory asks nothing"
    );
    assert_eq!(person.asks(), 1, "no second card");
}

#[test]
fn the_rung_is_not_offered_where_a_grant_already_holds_the_directory() {
    let w = World::new("covered");
    let person = Person::new("allow_once");
    let logs = crate::view::key(&w.logs());
    // The session's view as the boundary holds it: the directory is already in, read-only, so
    // there is nothing left for the card to widen.
    let mut g = AdjudicatedGate::new(Box::new(Person::new("allow_once")))
        .with_identity("s-test", "agent")
        .with_mode(crate::mode::Mode::WRITES_ALLOWED)
        .with_surroundings(crate::intent::Surroundings {
            home: Some(w.home.display().to_string()),
            workspace: Some(w.work.display().to_string()),
            shell: crate::intent::ShellTrust::Pinned {
                how: "test fixture".into(),
            },
            ..Default::default()
        })
        .with_tree_root("s-test")
        .with_granted_roots(crate::view::GrantedRoots::of(vec![(logs, false)]));
    let work = w.work.display().to_string();
    let args = json!({ "command": LS_AND_TAIL });
    let req = g.request_for(&shell(&args, &work));
    assert!(
        !req.options.iter().any(|o| o.id == "grant_read"),
        "a directory the view already holds is offered again: {:?}",
        person_ladder(&req)
    );
    assert_eq!(person.asks(), 0);
}

/// THE REPORT'S DEFECT at ask time: the reads name the session's OWN workspace, which it holds
/// read-write. The rung is not offered - taking it bound the workspace read-only and every later
/// command got `EROFS` - and the card says in words that the session already reaches it.
#[test]
fn a_card_on_reads_inside_the_workspace_refuses_the_rung_and_says_the_session_reaches_it() {
    let w = World::new("own-work");
    let person = Person::new("allow_once");
    let (mut g, _view) = gate(&w, &person);
    let work = w.work.display().to_string();
    std::fs::write(w.work.join("notes.md"), "one line\n").expect("a file in the workspace");
    let args = json!({ "command": format!("ls {work} && tail -n 5 {work}/notes.md") });
    let req = g.request_for(&shell(&args, &work));
    assert!(
        !req.options.iter().any(|o| o.id == "grant_read"),
        "the workspace is offered as a read grant: {:?}",
        person_ladder(&req)
    );
    let note = req.options_note.clone().unwrap_or_default();
    assert!(
        note.contains("already in this session's view") && note.contains("Nothing was asked"),
        "the card says the session already reaches it: {note}"
    );
    // The sentence that says what `grant read` DOES is not on a card that offers none.
    assert!(!note.contains("READ-ONLY"), "{note}");
    assert_eq!(person.asks(), 0, "asking for the request raises no card");
}

/// A directory that HOLDS the workspace is a real widening - the reads beside it - so the rung is
/// still offered there: the refusal is about "the session already has it", not about the shape.
#[test]
fn a_read_grant_of_a_directory_above_the_workspace_is_still_offered() {
    let mut w = World::new("above");
    // One level deeper than the home, so `tree` holds the workspace and not the operator's home:
    // a directory holding the home is refused by `read_grant_dir` itself, one rung earlier.
    let tree = w.dir.join("tree");
    std::fs::create_dir_all(tree.join("work")).expect("a tree above the workspace");
    w.work = tree.join("work");
    let person = Person::new("allow_once");
    let (mut g, _view) = gate(&w, &person);
    let work = w.work.display().to_string();
    let args = json!({ "command": format!("ls {}", tree.display()) });
    let req = g.request_for(&shell(&args, &work));
    assert!(
        req.options.iter().any(|o| o.id == "grant_read"),
        "a directory above the workspace is a real widening: {:?}",
        person_ladder(&req)
    );
}

/// A WIDE seat is the operator's own machine, and it is MASKED: `~/.config/letibot` is an empty
/// tmpfs there too, and `config_dir::readable` leaves through it every granted path inside it. So the
/// question in a wide view is not *is it writable* (everything is) but *does it land strictly inside
/// that mask* - and a path the machine already hands over is refused, in words that say so.
#[test]
fn a_wide_view_refuses_only_what_no_mask_could_be_made_to_show() {
    let w = World::new("wide");
    let config = w.home.join(".config/letibot");
    std::fs::create_dir_all(config.join("keys")).expect("the config directory");
    std::fs::write(config.join("keys/lab2x1"), "k").expect("a key inside it");
    let view = crate::exec::confine::ViewSpec::project_only(&w.work)
        .with_home(crate::exec::confine::HomeView::Dir(w.home.clone()))
        .wide()
        .masking([config.clone()]);
    let person = Person::new("allow_once");
    let mut g = AdjudicatedGate::new(Box::new(Person {
        answer: person.answer,
        asks: person.asks.clone(),
        ladders: person.ladders.clone(),
    }))
    .with_identity("s-test", "agent")
    .with_mode(crate::mode::Mode::WRITES_ALLOWED)
    .with_surroundings(crate::intent::Surroundings {
        home: Some(w.home.display().to_string()),
        workspace: Some(w.work.display().to_string()),
        shell: crate::intent::ShellTrust::Pinned {
            how: "test fixture".into(),
        },
        ..Default::default()
    })
    .with_tree_root("s-test")
    .with_boundary(
        Some(crate::exec::Boundary::namespaces(
            "a fixture's wide view",
            view,
            crate::exec::confine::Egress::Denied,
            Default::default(),
            Default::default(),
        )),
        None,
    );
    let work = w.work.display().to_string();

    // Strictly inside the mask: `config_dir::readable` leaves through what a grant names there, so
    // the rung is a real one and refusing it on `wide` alone would take it away.
    let args = json!({ "command": format!("ls {}", config.join("keys").display()) });
    let req = g.request_for(&shell(&args, &work));
    assert!(
        req.options.iter().any(|o| o.id == "grant_read"),
        "a path inside the mask is what a wide view's grant can still add: {:?}",
        person_ladder(&req)
    );
    let note = req.options_note.clone().unwrap_or_default();
    assert!(note.contains("READ-ONLY"), "{note}");

    // The machine already hands the rest over, so there is nothing to widen.
    let args = json!({ "command": format!("ls {}", w.logs().display()) });
    let req = g.request_for(&shell(&args, &work));
    assert!(
        !req.options.iter().any(|o| o.id == "grant_read"),
        "a wide view reaches this already: {:?}",
        person_ladder(&req)
    );
    let note = req.options_note.clone().unwrap_or_default();
    assert!(
        note.contains("reaches the whole machine") && note.contains("Nothing was asked"),
        "{note}"
    );
}

/// An answer from a head that saw an older card still names `grant_read` on the workspace. The call
/// runs no further - the rung is not in this card's ladder, so the answer names nothing the request
/// offered and a non-conforming answer never opens the gate - and no grant is kept, which is the
/// half that used to matter: at the base this answer bound the workspace read-only.
///
/// The command names the workspace under its REAL path while the session's own workspace is a
/// symlink to it, which is the shape that makes layer A judge a read-only command at exec (the
/// region is not lexically inside the checkout) and so raise a card. An answer a head gives and one
/// a seat gives through `leticode_answer` are the same `Reply::Permission` over the same socket and
/// are read by this one function, so this is the door both take.
#[test]
fn an_answer_naming_a_rung_the_card_did_not_offer_keeps_no_grant() {
    let w = World::new("stale");
    let link = w.dir.join("checkout");
    std::os::unix::fs::symlink(&w.work, &link).expect("a symlink to the workspace");
    let person = Person::new("grant_read");
    let (mut g, view) = gate_over(&w, &person, &link);
    let named = w.work.display().to_string();
    let opened_at = link.display().to_string();
    let args = json!({ "command": format!("ls {named}") });
    let call = shell(&args, &opened_at);
    let decision = g.admit(&call);
    assert_eq!(person.asks(), 1, "the card is raised");
    let GateDecision::Refuse { outcome, .. } = &decision else {
        panic!("an answer naming a rung the card does not offer opens nothing: {decision:?}");
    };
    let why = match outcome {
        letibot_transcript::ToolOutcome::NotRun { why } => why.clone(),
        other => panic!("not_run, not a denial: {other:?}"),
    };
    assert!(
        why.contains("did not offer"),
        "the refusal says the rung was never this card's: {why}"
    );
    assert!(
        w.ledger.kept().is_empty(),
        "no grant is kept for a path the session already holds: {:?}",
        w.ledger.kept()
    );
    assert_eq!(
        view.covers(&w.work.join("notes.md"), ViewAccess::Read),
        None,
        "and the record does not claim it"
    );
    assert_eq!(
        g.log.last().map(|r| r.effect),
        Some("refuse"),
        "the row is a refusal, not an allow"
    );
}
