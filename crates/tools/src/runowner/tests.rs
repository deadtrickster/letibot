//! The record and the three ways it is matched. What the gate does with a match is tested in
//! `adjudicate/tests/run_owner.rs`; these are the halves that stand on their own.

use super::*;
use crate::intent::{Baseline, ShellTrust, Surroundings};

const OTHER: &str = "s-1798000000000000001";
const ME: &str = "s-1798595060424384927";
/// A run id in the spelling the script mints: `<epoch>-<pid>`.
const ID: &str = "1735000000-4321";

fn sur() -> Surroundings {
    Surroundings {
        scratch: None,
        home: Some("/home/dead".into()),
        workspace: Some("/w".into()),
        shell: ShellTrust::Pinned { how: "test".into() },
        seen_hosts: Default::default(),
        session: Default::default(),
        programs: Default::default(),
        shell_path: None,
        granted: Vec::new(),
        guest: false,
        fleet_hosts: Default::default(),
    }
}

/// The reading layer A gives a line, which is all `Threat::of` reads. A line that neither destroys
/// nor signals has no threat, and the test that asks for one would be testing nothing.
fn threat(command: &str) -> Threat {
    Threat::of(command, &Baseline::of_command(command, &sur()))
        .unwrap_or_else(|| panic!("`{command}` was read as destroying and signalling nothing"))
}

fn record(run: &str, owner: &str, boxes: &[&str], pid: u32, at_ms: u64) -> Run {
    Run {
        run: run.into(),
        owner: owner.into(),
        boxes: boxes.iter().map(|b| b.to_string()).collect(),
        pids: vec![pid],
        at_ms,
        command: format!(
            "bash ~/letibot-build/bin/rcheck-iso.sh /w {} letibot-tools",
            boxes[0]
        ),
        ..Default::default()
    }
}

/// The line as a package spells it, from a worktree, at an address, under a host-key alias.
fn starter_line(id: Option<&str>) -> String {
    format!(
        "{}bash ~/letibot-build/bin/rcheck-iso.sh /w 192.168.1.144 lab1x2 \"letibot-tools\"",
        id.map(|i| format!("RCHECK_ID={i} ")).unwrap_or_default()
    )
}

#[test]
fn the_run_id_in_the_command_is_the_id_recorded() {
    let run = started(&starter_line(Some(ID)), OTHER, 1_735_000_000_000, 4242).expect("a run");
    assert_eq!(run.run, ID);
    assert!(
        !run.derived,
        "the command named it, so nothing was inferred"
    );
    assert_eq!(run.owner, OTHER);
    assert_eq!(run.pids, vec![4242]);
}

#[test]
fn a_run_id_the_script_mints_for_itself_is_recorded_as_inferred() {
    // `rid=${RCHECK_ID:-$(date +%s)-$$}`: without the assignment the id is the spawn's own second
    // and pid, which is exactly what the record has and what a refusal must say it inferred.
    let run = started(&starter_line(None), OTHER, 1_735_000_000_000, 4242).expect("a run");
    assert_eq!(run.run, "1735000000-4242");
    assert!(run.derived);
}

#[test]
fn both_spellings_of_the_box_the_line_carries_are_recorded() {
    let run = started(&starter_line(Some(ID)), OTHER, 1_735_000_000_000, 4242).expect("a run");
    // Positional 2 is the address, positional 3 the host-key alias. A later call under either is
    // the same machine, and one of the two is what a model happens to type.
    assert_eq!(run.boxes, vec!["192.168.1.144", "lab1x2"]);
    assert!(
        run.paths
            .iter()
            .any(|p| p == &format!("~/{CHECKOUT_PREFIX}{ID}")),
        "{:?}",
        run.paths
    );
    assert!(
        run.paths
            .iter()
            .any(|p| p == &format!("/mnt/nvme8/letibot/{TARGET_PREFIX}{ID}")),
        "{:?}",
        run.paths
    );
}

#[test]
fn a_run_started_without_a_machine_is_recorded_on_this_one() {
    let run = started(
        "sh ~/letibot-build/bin/rcheck.sh /w letibot-tools",
        OTHER,
        1_735_000_000_000,
        4242,
    )
    .expect("a run");
    assert_eq!(run.boxes, vec![LOCAL]);
}

#[test]
fn a_command_that_only_looks_at_a_run_claims_nothing() {
    // The first seat to `ls` a run's directory must not become its owner.
    assert!(
        started(
            &format!("ls -la ~/letibot-check-{ID}"),
            ME,
            1_735_000_000_000,
            1
        )
        .is_none()
    );
    assert!(started("cargo test -p letibot-tools", ME, 1_735_000_000_000, 1).is_none());
}

#[test]
fn a_record_stops_claiming_anything_at_the_age_the_script_cleans_up_at() {
    let at = now_ms();
    let fresh = record(ID, OTHER, &["lab1x2"], 4321, at - 1000);
    assert!(fresh.is_live(at));
    // `rcheck-iso.sh` deletes ANOTHER run's leftover directories at six hours: past that the run
    // is gone whether or not anyone recorded it, and a claim about it is a claim about a ghost.
    let stale = record(
        ID,
        OTHER,
        &["lab1x2"],
        4321,
        at - STALE.as_millis() as u64 - 1,
    );
    assert!(!stale.is_live(at));
}

#[test]
fn a_line_that_does_not_parse_costs_the_other_records_nothing() {
    let dir = crate::backend::tempdir::TempDir::new();
    let file = dir.path().join(LEDGER);
    let at = now_ms();
    let good = serde_json::to_string(&record(ID, OTHER, &["lab1x2"], 4321, at - 1000)).unwrap();
    // A record from a build this box has not caught up with, and a torn last line.
    std::fs::write(
        &file,
        format!("{{\"run\":\"from-a-newer-build\",\"extra\":true}}\n{good}\n{{trunc\n"),
    )
    .expect("write the ledger");
    let runs = read(&file, at);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].run, ID);
}

#[test]
fn append_then_read_round_trips_and_a_stale_record_is_gone() {
    let dir = crate::backend::tempdir::TempDir::new();
    let file = dir.path().join(LEDGER);
    let at = now_ms();
    let mine = record("1735000000-1", ME, &["lab1x2"], 1, at - 1000);
    append(&file, &mine, at).expect("append");
    let theirs = record(ID, OTHER, &["192.168.1.144", "lab1x2"], 4321, at - 500);
    append(&file, &theirs, at).expect("append");
    let dead = record(
        "1700000000-9",
        OTHER,
        &["lab1x2"],
        9,
        at - STALE.as_millis() as u64 - 1,
    );
    append(&file, &dead, at).expect("append");
    let runs = read(&file, at);
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[0].run, "1735000000-1", "oldest first");
    assert_eq!(runs[1].run, ID);
}

#[test]
fn a_writer_records_only_the_runs_a_command_starts() {
    let dir = crate::backend::tempdir::TempDir::new();
    let file = dir.path().join(LEDGER);
    let writer = Writer {
        owner: ME.into(),
        file: file.clone(),
    };
    writer.note("ls ~/letibot-check-1735000000-4321 && cargo build", 1);
    assert!(
        read(&file, now_ms()).is_empty(),
        "a look at a run is not a claim on it"
    );
    writer.note(&starter_line(Some(ID)), 4242);
    let runs = read(&file, now_ms());
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].owner, ME);
    assert_eq!(runs[0].run, ID);
}

#[test]
fn normalize_box_puts_the_spellings_one_line_carries_on_one_name() {
    assert_eq!(normalize_box("dead@192.168.1.144"), "192.168.1.144");
    assert_eq!(normalize_box("192.168.1.144:22"), "192.168.1.144");
    assert_eq!(normalize_box("Lab1X2"), "lab1x2");
    assert_eq!(normalize_box("lab1x2.home.khaprov.com"), "lab1x2");
    assert_eq!(normalize_box(" lab1x2/ "), "lab1x2");
    // An address keeps all four octets: its first label is `192`, and every machine on the LAN
    // would otherwise be the same box as every other.
    assert_ne!(
        normalize_box("192.168.1.144"),
        normalize_box("192.168.1.55")
    );
    assert_eq!(normalize_box("LOCAL"), "local");
}

#[test]
fn another_sessions_run_is_refused_and_asking_for_ones_own_is_not() {
    let at = now_ms();
    let runs = vec![record(
        ID,
        OTHER,
        &["192.168.1.144", "lab1x2"],
        4321,
        at - 1000,
    )];
    let line = format!("ssh 192.168.1.144 'rm -rf ~/letibot-check-{ID}'");
    let v = hit(&runs, ME, &threat(&line)).expect("the other session's run is hit");
    assert_eq!(v.run.owner, OTHER);
    assert!(v.hit.contains(ID), "{}", v.hit);
    // The same line from the owner of the record is the work it is doing.
    assert!(hit(&runs, OTHER, &threat(&line)).is_none());
}

#[test]
fn a_wildcard_over_every_run_on_the_box_is_refused_when_one_is_live_there() {
    let at = now_ms();
    let line = format!("rm -rf ~/{CHECKOUT_PREFIX}*");
    // The glob is read from the WORDS. Layer A cannot place a target it has not expanded, so a
    // destroy that names one arrives with no scoped target at all, and the wildcard is the whole
    // of the danger.
    let t = threat(&line);
    assert!(
        t.patterns.iter().any(|p| p.contains(CHECKOUT_PREFIX)),
        "the wildcard itself is what is matched: {:?}",
        t.patterns
    );
    // On the box the run lives on, a foreign run is taken by it.
    let here = vec![record(ID, OTHER, &[LOCAL], 4321, at - 1000)];
    let v = hit(&here, ME, &t).expect("a wildcard takes the other run with it");
    assert!(v.hit.contains("wildcard"), "{}", v.hit);
    // The same wildcard through an `ssh` is the same call on that machine.
    let there = vec![record(ID, OTHER, &["lab1x2"], 4321, at - 1000)];
    assert!(
        hit(&there, ME, &threat(&format!("ssh lab1x2 '{line}'"))).is_some(),
        "the wildcard through an ssh reaches the run recorded there"
    );
    // And it does not reach a run on a machine the call does not aim at: the directories are
    // per-box, and this box's glob says nothing about another one's.
    assert!(hit(&there, ME, &t).is_none());
    // With nothing live to take, the same wildcard is the session cleaning up after itself.
    assert!(hit(&[], ME, &t).is_none());
    // A listing over the same glob destroys nothing, so it is not read as this at all.
    let ls = format!("ls ~/{CHECKOUT_PREFIX}*");
    assert!(Threat::of(&ls, &Baseline::of_command(&ls, &sur())).is_none());
}

#[test]
fn a_record_of_a_run_on_another_box_is_not_reached() {
    let at = now_ms();
    let runs = vec![record(ID, OTHER, &["10.0.0.9"], 4321, at - 1000)];
    assert!(
        hit(
            &runs,
            ME,
            &threat(&format!("ssh lab1x2 'rm -rf ~/letibot-check-{ID}'"))
        )
        .is_none(),
        "the same id on a machine this call does not aim at"
    );
    // And the alias is the same machine as the address, because the record carries both.
    assert!(
        hit(
            &runs,
            ME,
            &threat(&format!("ssh 10.0.0.9 'rm -rf ~/letibot-check-{ID}'"))
        )
        .is_some()
    );
}

#[test]
fn a_signal_at_the_pid_this_box_started_for_it_is_refused() {
    let at = now_ms();
    let runs = vec![record(ID, OTHER, &["lab1x2"], 4321, at - 1000)];
    let v = hit(&runs, ME, &threat("kill -9 4321")).expect("the pid is the run's");
    assert!(v.hit.contains("4321"), "{}", v.hit);
    assert!(hit(&runs, OTHER, &threat("kill -9 4321")).is_none());
    // A pid nobody recorded is today's behaviour: the ask, not this refusal.
    assert!(hit(&runs, ME, &threat("kill -9 9999")).is_none());
}

#[test]
fn a_call_that_destroys_and_signals_nothing_never_reads_the_file() {
    // The gate opens the ledger only when `Threat::of` answers, so most calls never touch it.
    assert!(
        Threat::of("git status", &Baseline::of_command("git status", &sur())).is_none(),
        "a read-only call is not a threat"
    );
    let t = threat("rm -rf ~/letibot-check-1735000000-4321");
    assert_eq!(t.boxes, vec![LOCAL]);
    assert!(t.pids.is_empty());
    assert!(
        t.targets
            .iter()
            .any(|s| s.contains(&format!("{CHECKOUT_PREFIX}1735000000-4321"))),
        "{:?}",
        t.targets
    );
}

#[test]
fn a_refusal_names_the_owner_and_says_nothing_was_removed() {
    let at = now_ms();
    let run = Run {
        run: ID.into(),
        owner: OTHER.into(),
        boxes: vec!["lab1x2".into()],
        paths: vec![format!("~/{CHECKOUT_PREFIX}{ID}")],
        pids: vec![4321],
        at_ms: at - 5 * 60_000,
        derived: true,
        command: starter_line(None),
    };
    let said = Violation {
        run,
        hit: format!("`~/letibot-check-{ID}` names that run"),
    }
    .said();
    assert!(said.contains(OTHER), "{said}");
    assert!(said.contains(ID), "{said}");
    assert!(said.contains("Nothing was killed or removed"), "{said}");
    // An inferred id is a weaker claim, and the reader of the record is told which they have.
    assert!(said.contains("inferred"), "{said}");
}
