//! `letibot findings verify` runs one finding's repro on one sha IN A FIRECODE VM and records what
//! it said (WP33b). The claim this file exists for is the one a verdict alone cannot show: that the
//! run happened there and not here, on that sha and not this checkout.
//!
//! The VM is a script. `$FIRECODE_BIN` is the first place the runner looks, so a fixture hands it a
//! file that records what it was asked and where it was asked to run it, then plays the VM by
//! running the step it was handed in that directory. `doctor` is answered the way a working
//! firecode answers it, so the runner's own readiness check is the real one.

use std::path::PathBuf;

use letibot_tokencore::store::{
    EvidenceVerdict, FindingEvidence, FindingRow, FindingStatus, Store,
};

/// The key a set opens its project file by. The findings tables are the shared file's, so this only
/// names the file opened beside them; `gc`'s acts fall back to the same one.
const KEY: &str = "000000000000";

/// The VM a fixture plays: `doctor` answered, and a `run` that records its argv, its working
/// directory and the sha of the tree it was `cd`'d into before it runs the step it was handed.
const FAKE_FIRECODE: &str = r#"#!/bin/sh
case "${1:-}" in
  doctor) exit 0 ;;
  down)
    # The runner discards the VM once the verdict is in. That is not a run, so it is not in the
    # record of runs: a fixture that wants it reads $VMTEARDOWN.
    printf '%s\n' "$*" >>"${VMTEARDOWN:-/dev/null}"
    exit 0 ;;
esac
{
  echo "cwd=$PWD"
  echo "head=$(git rev-parse HEAD 2>/dev/null || echo none)"
  for a in "$@"; do printf 'arg=%s\n' "$a"; done
} >>"$VMRECORD"
if [ -n "${VM_NO_STEP:-}" ]; then
  # The refusal a real firecode makes when it has no machine to give: an answer of its own, and
  # never the repro's.
  echo 'firecode: no tap available' >&2
  exit 1
fi
step=''
prev=''
for a in "$@"; do
  [ "$prev" = '-c' ] && step="$a"
  prev="$a"
done
[ -n "$step" ] || exit 7
bash -c "$step"
"#;

fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-findings-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// A box for one verify: a repository with a finding's repro in it, a store with the finding's
/// row, and a fake firecode to play the VM.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let f = Fixture { root: scratch(tag) };
        std::fs::create_dir_all(f.repo()).expect("a repository directory");
        let out = letibot_testenv::git_in(f.repo())
            .args(["init", "-q", "-b", "main"])
            .output()
            .expect("git init runs");
        assert!(out.status.success(), "git init: {out:?}");
        letibot_testenv::repo_config(&f.repo());
        std::fs::create_dir_all(f.home()).expect("a home");
        std::fs::create_dir_all(f.tmp()).expect("a tmp");
        std::fs::create_dir_all(f.fake().parent().expect("the bin directory")).expect("a bin");
        // A store the way a box has one: a split set, so the findings tables are in `shared.db`.
        Store::open_set(&f.store(), KEY).expect("a split store");
        letibot_tools::testing::write_exec(&f.fake(), FAKE_FIRECODE.as_bytes());
        f
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }
    fn store(&self) -> PathBuf {
        self.root.join("data")
    }
    fn home(&self) -> PathBuf {
        self.root.join("home")
    }
    /// Where the runner puts the checkout it builds for the VM: `TMPDIR` is handed to it so a kept
    /// tree is inside the fixture and a removed one can be seen to have gone.
    fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }
    fn fake(&self) -> PathBuf {
        self.root.join("bin/firecode")
    }
    fn record(&self) -> PathBuf {
        self.root.join("vm-record")
    }

    /// What the runner asked firecode to discard when the verdict was in.
    fn teardown(&self) -> PathBuf {
        self.root.join("vm-teardown")
    }

    /// `git` in the fixture's repository, and a failure that names the step it was.
    fn git(&self, args: &[&str]) -> String {
        let out = letibot_testenv::git_in(self.repo())
            .args(args)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// One commit adding `docs/review/<id>/repro.sh` with `body`, and the sha it made.
    fn commit_repro(&self, id: &str, body: &str) -> String {
        let dir = self.repo().join("docs/review").join(id);
        std::fs::create_dir_all(&dir).expect("the finding's directory");
        std::fs::write(dir.join("repro.sh"), body).expect("the repro");
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", &format!("repro for {id}")]);
        self.head()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// The store, opened the way the runner opens it.
    fn handle(&self) -> Store {
        Store::open_set_existing(&self.store(), KEY).expect("the store the fixture made")
    }

    /// The finding's row, or `None` when the table does not carry it.
    fn finding(&self, id: &str) -> Option<FindingRow> {
        self.handle().finding(id).expect("the table reads")
    }

    /// The finding's evidence log, oldest run first.
    fn evidence(&self, id: &str) -> Vec<FindingEvidence> {
        self.finding(id).map(|f| f.evidence).unwrap_or_default()
    }

    /// File a finding the way its owner would: the axes only, no evidence.
    fn put_finding(&self, id: &str, status: FindingStatus) {
        self.handle()
            .put_finding(&FindingRow {
                id: id.to_string(),
                status,
                upstream: None,
                created_ms: 1_700_000_000_000,
                updated_ms: 1_700_000_000_000,
                evidence: Vec::new(),
            })
            .expect("a finding row");
    }

    /// What the VM was asked, and where it ran it.
    fn vm(&self) -> String {
        std::fs::read_to_string(self.record()).unwrap_or_default()
    }

    /// The argv the fake firecode was handed, in order.
    fn vm_args(&self) -> Vec<String> {
        self.vm()
            .lines()
            .filter_map(|l| l.strip_prefix("arg="))
            .map(|s| s.to_string())
            .collect()
    }

    /// The directory the fake ran the step in.
    fn vm_cwd(&self) -> String {
        self.vm()
            .lines()
            .find_map(|l| l.strip_prefix("cwd="))
            .unwrap_or_default()
            .to_string()
    }

    fn verify(&self, args: &[&str]) -> (i32, String) {
        self.verify_env(&[], args)
    }

    /// `letibot findings <args>` as a person on this box runs it: from inside the repository, with
    /// the fake firecode as the box's firecode and this fixture's store named.
    fn verify_env(&self, extra: &[(&str, &str)], args: &[&str]) -> (i32, String) {
        let mut cmd = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"));
        cmd.arg("findings")
            .args(args)
            .current_dir(self.repo())
            .env("HOME", self.home())
            .env("TMPDIR", self.tmp())
            .env("FIRECODE_BIN", self.fake())
            .env("VMRECORD", self.record())
            .env("VMTEARDOWN", self.teardown())
            .env_remove("LETIBOT_STORE");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("the multicall runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }
}

/// Whether a VM can be started here at all: the runner refuses where `/dev/kvm` is missing, and a
/// fixture cannot make the device node.
fn vm_here() -> bool {
    !cfg!(target_os = "linux") || std::fs::metadata("/dev/kvm").is_ok()
}

#[test]
fn a_repro_that_exits_zero_records_not_reproduced_for_that_sha() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("not-reproduced");
    let sha = f.commit_repro("R1", "#!/bin/sh\nexit 0\n");
    f.put_finding("R1", FindingStatus::Open);
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R1", "--sha", &sha, "--store", &store]);
    assert_eq!(code, 0, "the runner said: {out}");
    let ev = f.evidence("R1");
    assert_eq!(ev.len(), 1, "one row for one run: {out}");
    assert_eq!(ev[0].verdict, EvidenceVerdict::NotReproduced);
    assert_eq!(ev[0].sha, sha, "the row is keyed by the full sha");
    assert!(
        ev[0]
            .run_id
            .as_deref()
            .unwrap_or_default()
            .starts_with("findings-r1-"),
        "the row names the run behind it: {ev:?}"
    );
}

#[test]
fn a_repro_that_exits_nonzero_records_reproduced() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("reproduced");
    let sha = f.commit_repro("R1", "#!/bin/sh\necho still broken\nexit 3\n");
    f.put_finding("R1", FindingStatus::Fixed);
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R1", "--sha", &sha, "--store", &store]);
    assert_eq!(code, 1, "a finding that reproduces is not a success: {out}");
    let ev = f.evidence("R1");
    assert_eq!(ev.len(), 1, "one row for one run: {out}");
    assert_eq!(ev[0].verdict, EvidenceVerdict::Reproduced);
    assert!(
        out.contains("still broken"),
        "what the repro said is shown: {out}"
    );
    // The verdict is evidence, not a status change: the record's own axis stays where its owner
    // left it until somebody moves it.
    assert_eq!(
        f.finding("R1").map(|f| f.status),
        Some(FindingStatus::Fixed),
        "a run does not rewrite our status on the finding"
    );
}

#[test]
fn the_repro_runs_in_the_vm_on_that_sha_and_never_on_the_host() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("vm-not-host");
    // Where the repro ran is what is claimed, and the tree it ran in is gone before this is read:
    // the script marks a file OUTSIDE the tree, and the `cwd=` the fake left says the run was in it.
    let marker = f.root.join("RAN-HERE");
    let sha = f.commit_repro("R1", "#!/bin/sh\ntouch \"$MARKER\"\nexit 0\n");
    f.put_finding("R1", FindingStatus::Open);
    let store = f.store().display().to_string();
    let (code, out) = f.verify_env(
        &[("MARKER", &marker.display().to_string())],
        &["verify", "R1", "--sha", &sha, "--store", &store],
    );
    assert_eq!(code, 0, "the runner said: {out}");
    let tree = PathBuf::from(f.vm_cwd());
    assert!(!f.vm_cwd().is_empty(), "the fake said where it ran: {out}");
    assert_ne!(
        tree,
        f.repo(),
        "the VM did not run in the caller's checkout"
    );
    assert!(
        tree.starts_with(f.tmp()),
        "the checkout it ran in is the runner's own: {}",
        f.vm_cwd()
    );
    assert!(
        marker.is_file(),
        "the repro ran, and the fake said where: {}",
        f.vm_cwd()
    );
    assert!(
        !f.repo().join("RAN-HERE").is_file(),
        "the repro never ran on this host"
    );
    // The tree was the requested sha, not the caller's HEAD.
    let head = f
        .vm()
        .lines()
        .find_map(|l| l.strip_prefix("head="))
        .unwrap_or_default()
        .to_string();
    assert_eq!(head, sha, "the VM's tree is the sha the run asked for");
    // And the run is stamped as a findings run, ephemeral, over that tree.
    let args = f.vm_args();
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--purpose" && w[1] == "ephemeral"),
        "a findings VM has nothing to keep: {args:?}"
    );
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--project" && w[1] == f.vm_cwd()),
        "the VM was pointed at the checkout it ran in: {args:?}"
    );
    assert!(
        args.windows(2)
            .any(|w| w[0] == "--owner" && w[1].starts_with("letibot:findings-r1:")),
        "the VM is filed under the run that started it, not under a gate: {args:?}"
    );
    assert!(
        args.iter().any(|a| a.contains("docs/review/R1/repro.sh")),
        "the step is the finding's own repro: {args:?}"
    );
    // The checkout is disposable and was disposed of: the verdict is the record.
    assert!(!tree.exists(), "the run's checkout was removed after it");
}

/// A findings VM is started for one tree and one run, and nothing later reads it: the gate's rule
/// is that it is discarded once the verdict is in, and a run that timed out needs the reaping most
/// of all - its VM is the one still holding a machine.
#[test]
fn the_vm_is_discarded_when_the_verdict_is_in() {
    if cfg!(target_os = "macos") {
        // `firecode sh` there is a throwaway layer over the directory: there is no VM to discard.
        return;
    }
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("discard-vm");
    let sha = f.commit_repro("R1", "#!/bin/sh\nexit 1\n");
    f.put_finding("R1", FindingStatus::Open);
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R1", "--sha", &sha, "--store", &store]);
    assert_eq!(code, 1, "the verdict is the exit code: {out}");
    let down = std::fs::read_to_string(f.teardown())
        .unwrap_or_else(|e| panic!("the runner discarded its VM ({out}): {e}"));
    assert!(down.contains("--discard"), "{down}");
    assert!(
        down.contains("letibot-findings-r1-"),
        "what is discarded is the project this run made: {down}"
    );
}

#[test]
fn a_kept_tree_is_left_where_it_was_and_named() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("keep-tree");
    let sha = f.commit_repro("R1", "#!/bin/sh\ntouch RAN-HERE\nexit 1\n");
    f.put_finding("R1", FindingStatus::Open);
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R1", "--sha", &sha, "--store", &store, "--keep"]);
    assert_eq!(code, 1, "the verdict is the exit code: {out}");
    let tree = PathBuf::from(f.vm_cwd());
    assert!(
        tree.join("RAN-HERE").is_file(),
        "`--keep` left the tree the VM ran in"
    );
    assert!(out.contains(&f.vm_cwd()), "and said where it is: {out}");
}

#[test]
fn a_box_that_cannot_start_a_vm_is_refused_and_writes_nothing() {
    let f = Fixture::new("no-firecode");
    let sha = f.commit_repro("R1", "#!/bin/sh\ntouch RAN-HERE\nexit 0\n");
    let store = f.store().display().to_string();
    let (code, out) = f.verify_env(
        &[("FIRECODE_BIN", "/nonexistent/firecode")],
        &["verify", "R1", "--sha", &sha, "--store", &store],
    );
    assert_eq!(code, 2, "a box with no VM is a refusal: {out}");
    assert!(f.finding("R1").is_none(), "nothing was filed: {out}");
    assert!(f.evidence("R1").is_empty(), "nothing was recorded: {out}");
    assert!(
        !f.repo().join("RAN-HERE").is_file(),
        "and the repro was not run here instead: {out}"
    );
    assert!(!f.record().exists(), "no VM was asked for: {out}");
    assert!(
        out.contains("host"),
        "the refusal says it did not fall back to the host: {out}"
    );
}

#[test]
fn a_finding_with_no_repro_at_that_sha_is_refused_by_name() {
    let f = Fixture::new("no-repro");
    let sha = f.commit_repro("R1", "#!/bin/sh\nexit 0\n");
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R9", "--sha", &sha, "--store", &store]);
    assert_eq!(code, 2, "a finding with no repro is a refusal: {out}");
    assert!(
        out.contains("docs/review/R9/repro.sh"),
        "the missing path is named: {out}"
    );
    assert!(
        f.finding("R9").is_none(),
        "a typo is not filed as a finding"
    );
    assert!(!f.record().exists(), "and no VM was asked for");
}

#[test]
fn an_unknown_sha_is_refused_by_name() {
    let f = Fixture::new("no-sha");
    f.commit_repro("R1", "#!/bin/sh\nexit 0\n");
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R1", "--sha", "notacommit", "--store", &store]);
    assert_eq!(
        code, 2,
        "a sha this repository has not got is a refusal: {out}"
    );
    assert!(out.contains("notacommit"), "the sha is named: {out}");
    assert!(f.evidence("R1").is_empty(), "nothing was recorded");
    assert!(!f.record().exists(), "and no VM was asked for");
}

#[test]
fn a_run_that_never_answers_records_error_and_keeps_its_run_id() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("timeout");
    let sha = f.commit_repro("R1", "#!/bin/sh\nsleep 120\n");
    f.put_finding("R1", FindingStatus::Open);
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&[
        "verify",
        "R1",
        "--sha",
        &sha,
        "--store",
        &store,
        "--timeout",
        "1s",
    ]);
    assert_eq!(code, 3, "a run that never came back is neither way: {out}");
    let ev = f.evidence("R1");
    assert_eq!(ev.len(), 1, "the failed run is still a run: {out}");
    assert_eq!(ev[0].verdict, EvidenceVerdict::Error);
    assert!(ev[0].run_id.is_some(), "and it names the run: {ev:?}");
}

#[test]
fn a_vm_that_never_reached_the_repro_records_error_not_reproduced() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("no-step");
    // A repro that would have said `reproduced`: what the fake refuses to do is the point.
    let sha = f.commit_repro("R1", "#!/bin/sh\nexit 1\n");
    f.put_finding("R1", FindingStatus::Open);
    let store = f.store().display().to_string();
    let (code, out) = f.verify_env(
        &[("VM_NO_STEP", "1")],
        &["verify", "R1", "--sha", &sha, "--store", &store],
    );
    assert_eq!(
        code, 3,
        "a VM that refused is not a verdict on the bug: {out}"
    );
    let ev = f.evidence("R1");
    assert_eq!(ev.len(), 1, "the attempt is recorded as what it was: {out}");
    assert_eq!(ev[0].verdict, EvidenceVerdict::Error);
    assert!(
        out.contains("no tap available"),
        "what firecode said is shown: {out}"
    );
}

#[test]
fn verify_files_the_finding_when_the_table_has_none() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("files-it");
    let sha = f.commit_repro("R2", "#!/bin/sh\nexit 0\n");
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R2", "--sha", &sha, "--store", &store]);
    assert_eq!(code, 0, "the runner said: {out}");
    let row = f.finding("R2").expect("the finding is in the table");
    assert_eq!(row.status, FindingStatus::Open, "filed as open");
    assert_eq!(row.evidence.len(), 1, "with the run that proved it exists");
    assert!(
        out.contains("open"),
        "and the runner says it filed it: {out}"
    );
}

#[test]
fn the_log_keeps_one_row_per_run_and_per_sha() {
    if !vm_here() {
        eprintln!("skip: no /dev/kvm here, so no VM to run the repro in");
        return;
    }
    let f = Fixture::new("two-shas");
    let first = f.commit_repro("R1", "#!/bin/sh\nexit 1\n");
    f.put_finding("R1", FindingStatus::Open);
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R1", "--sha", &first, "--store", &store]);
    assert_eq!(code, 1, "the bug is there on the first sha: {out}");
    // The next commit fixes the repro's subject: the same script, a different answer.
    let second = f.commit_repro("R1", "#!/bin/sh\nexit 0\n");
    assert_ne!(first, second);
    let (code, out) = f.verify(&["verify", "R1", "--sha", &second, "--store", &store]);
    assert_eq!(code, 0, "and not on the second: {out}");
    let ev = f.evidence("R1");
    assert_eq!(
        ev.len(),
        2,
        "re-verifying is a new row, not a rewrite: {out}"
    );
    assert_eq!(ev[0].verdict, EvidenceVerdict::Reproduced, "oldest first");
    assert_eq!(ev[0].sha, first);
    assert_eq!(ev[1].verdict, EvidenceVerdict::NotReproduced);
    assert_eq!(ev[1].sha, second);
}

#[test]
fn a_line_without_a_sha_is_refused_before_anything_runs() {
    let f = Fixture::new("no-sha-flag");
    f.commit_repro("R1", "#!/bin/sh\nexit 0\n");
    let store = f.store().display().to_string();
    let (code, out) = f.verify(&["verify", "R1", "--store", &store]);
    assert_eq!(code, 2, "the sha is not optional: {out}");
    assert!(out.contains("--sha"), "and the refusal says so: {out}");
    assert!(f.evidence("R1").is_empty(), "nothing was recorded");
    assert!(!f.record().exists(), "and no VM was asked for");
}

#[test]
fn findings_is_a_verb_word_and_verify_is_its_page() {
    let out = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"))
        .args(["--check-word", "findings"])
        .output()
        .expect("the multicall runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "verb",
        "the launcher must be able to ask"
    );
    let f = Fixture::new("help");
    let (code, out) = f.verify(&["--help"]);
    assert_eq!(code, 0, "the page prints: {out}");
    assert!(out.contains("verify"), "and names its verb: {out}");
    assert!(
        out.contains("firecode"),
        "and says where the repro runs: {out}"
    );
}
