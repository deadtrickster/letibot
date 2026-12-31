//! `letibot findings verify` — WP33b: the findings table's repro runner.
//!
//! A finding's narrative is markdown in `docs/review`; its verdict is a run. Each finding names
//! one script — `docs/review/<id>/repro.sh`, which exits 0 when the bug is ABSENT — and this verb
//! runs it in a firecode VM over one sha and appends what it said to that finding's evidence
//! (33a's `finding_evidence`). Rows keyed by sha are what let the findings page (33c) answer "is
//! it still there on what is deployed" with a row instead of a claim.
//!
//! **The repro never runs on this host.** A box that cannot start a VM is refused, and a refusal
//! writes nothing: an evidence row means a run happened, which is why `run_id` is never NULL on a
//! row this writes. `gate_in = "firecode"` keeps the same rule for the same reason
//! (`mergequeue::gate_firecode`) — no VM leaves the question unasked rather than answered wrong.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use letibot_harnessd::mergequeue::gate_firecode::{Doctor, Ready as _};
use letibot_tokencore::store::{
    EvidenceVerdict, FindingEvidence, FindingRow, FindingStatus, Store,
};
use letibot_tools::firecode::cli::{Purpose, Stamp};
use letibot_tools::git;
use letibot_tools::lifecycle;
use letibot_tools::rpc::{Ended, run_bounded};

use crate::gc::span_ms;

pub const USAGE: &str = "\
letibot findings verify ID --sha SHA [--repo PATH] [--store DIR] [--timeout 30m] [--keep]

  ID         the finding's id: the directory under docs/review its repro is in
  --sha      the version to test: a sha, or a ref this repository has (`main`, `HEAD`)
  --repo     the repository to read the repro from (default: the one this is run in)
  --store    the store the verdict is recorded in (the launcher hands it this)
  --timeout  how long the repro may run before the answer is neither way (default 30m)
  --keep     leave the checkout the VM ran in where it is, and name it

  The repro is `docs/review/<ID>/repro.sh` IN THAT TREE, and it exits 0 when the bug is ABSENT.
  It runs in a firecode VM over a checkout of that sha and never on this host: a box that cannot
  start a VM is refused and records nothing. The checkout the VM is handed is a worktree of this
  repository, so a `git` inside the script has no repository to ask.

  The verdict is appended to the finding's evidence for that sha with this run's id, so verifying
  one sha twice is two rows and `main` and a sha are two answers to the same question. A finding
  the table does not carry yet is filed as `open` first — the repro script in the tree is what
  says it is a finding at all.

  exit  0 the repro exited 0: the bug is not in that version   (not_reproduced)
        1 the repro exited non-zero: it is                      (reproduced)
        2 refused: nothing ran (a typo, no repro at that sha, no firecode on this box)
        3 the VM ran and established neither way — it timed out, or never reached the script
            (recorded as `error`)

  example:
    letibot findings verify R716 --sha origin/main
";

/// Where a finding's repro lives, by the id its narrative carries.
const REPRO_DIR: &str = "docs/review";
/// What the step prints with the repro's own exit code. Without it a firecode that never got as
/// far as the script — no tap, a failed boot — answers with a status of ITS OWN, and a box fault
/// would be recorded as `reproduced`.
const SENTINEL: &str = "__LETIBOT_REPRO_EXIT__";
/// A repro that builds the product is minutes, not seconds.
const DEFAULT_TIMEOUT: &str = "30m";
/// The findings tables are the shared file's (`store::split`), so the runner opens a SET and lets
/// the routing place the rows; the key only names the project file opened beside them, and `gc`'s
/// acts fall back to the same one.
const STORE_KEY: &str = "000000000000";
/// How much of the repro's own output is repeated. The run's full log is not kept: the verdict is
/// the record, and whoever needs the whole thing re-runs with `--keep`.
const TAIL_LINES: usize = 20;

/// One `letibot findings` line.
#[derive(Debug)]
pub enum Action {
    Verify(Verify),
    Usage,
}

/// `findings verify`: one finding, one version, and where to record the answer.
#[derive(Debug)]
pub struct Verify {
    pub id: String,
    pub sha: String,
    pub repo: Option<PathBuf>,
    pub store: Option<PathBuf>,
    pub timeout: Duration,
    pub keep: bool,
}

pub fn run(args: &[String]) -> ExitCode {
    match parse(args) {
        Err(bad) => {
            eprintln!("letibot: {bad}");
            ExitCode::from(2)
        }
        Ok(Action::Usage) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Action::Verify(v)) => match verify(v) {
            Ok(ran) => {
                print!("{}", ran.report());
                ExitCode::from(match ran.verdict {
                    // The repro's own contract, handed to the shell: 0 is "the bug is not here".
                    EvidenceVerdict::NotReproduced => 0,
                    EvidenceVerdict::Reproduced => 1,
                    EvidenceVerdict::Error => 3,
                })
            }
            Err(why) => {
                eprintln!("letibot: {why}");
                ExitCode::from(2)
            }
        },
    }
}

/// One verb line, split into the finding, the version and the places to read and write. Every
/// refusal here happens before a repository is opened, let alone a VM.
pub fn parse(args: &[String]) -> Result<Action, String> {
    let Some(first) = args.first().map(|s| s.as_str()) else {
        return Ok(Action::Usage);
    };
    match first {
        "--help" | "-h" | "help" => return Ok(Action::Usage),
        "verify" => {}
        other => {
            return Err(format!(
                "`findings {other}` is not a thing: `verify` is (`letibot findings --help`)"
            ));
        }
    }
    let mut id: Option<String> = None;
    let mut sha: Option<String> = None;
    let mut repo: Option<PathBuf> = None;
    let mut store: Option<PathBuf> = None;
    let mut timeout = DEFAULT_TIMEOUT;
    let mut keep = false;
    let mut it = args[1..].iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--sha" => sha = Some(value(&mut it, "--sha")?.to_string()),
            "--repo" => repo = Some(PathBuf::from(value(&mut it, "--repo")?)),
            "--store" => store = Some(PathBuf::from(value(&mut it, "--store")?)),
            "--timeout" => timeout = value(&mut it, "--timeout")?,
            "--keep" => keep = true,
            "--help" | "-h" => return Ok(Action::Usage),
            other if other.starts_with('-') => return Err(format!("no such flag: {other}")),
            other => {
                if let Some(held) = &id {
                    return Err(format!(
                        "one finding at a time, and it already has `{held}` (`{other}`)"
                    ));
                }
                id = Some(other.to_string());
            }
        }
    }
    let id = id.ok_or("findings verify needs a finding id: `findings verify R716 --sha <sha>`")?;
    check_id(&id)?;
    let sha = sha.ok_or(
        "findings verify needs `--sha`: the answer is per version, which is the whole point of \
         the record",
    )?;
    if sha.starts_with('-') {
        return Err(format!("`{sha}` is not a sha or a ref"));
    }
    let within = span_ms(timeout)?;
    if within <= 0 {
        return Err(format!(
            "`{timeout}` is no time at all: `--timeout` takes a span like `30m`"
        ));
    }
    Ok(Action::Verify(Verify {
        id,
        sha,
        repo,
        store,
        timeout: Duration::from_millis(within as u64),
        keep,
    }))
}

fn value<'a>(it: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<&'a str, String> {
    it.next()
        .map(|s| s.as_str())
        .ok_or_else(|| format!("`{flag}` needs a value after it"))
}

/// The id is a path component, a shell word and a store key: `R716`, `R12a`, `2026-11-16-x`.
fn check_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && !id.starts_with('-')
        && id != "."
        && id != ".."
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "`{id}` is not a finding id: letters, digits, `.`, `_` and `-`, and no `/`"
        ))
    }
}

/// What one verify ended with, and everything the report needs to say it.
struct Ran {
    id: String,
    sha: String,
    run_id: String,
    verdict: EvidenceVerdict,
    /// How the verdict was reached, in one line.
    how: String,
    /// The repro's own last words, kept when the answer is one a person will want to check.
    said: String,
    /// The finding row this run filed before it could record against it.
    filed: bool,
    /// Where the checkout is, when `--keep` said to leave it.
    kept: Option<PathBuf>,
}

impl Ran {
    /// The verdict first, then the run that reached it, then what the repro said.
    fn report(&self) -> String {
        let mut out = format!(
            "{} @ {} {} -> {}\n  run  {}\n  {}\n",
            self.id,
            short(&self.sha),
            repro_path(&self.id),
            self.verdict.word(),
            self.run_id,
            self.how,
        );
        if self.filed {
            out.push_str(&format!(
                "  {} was not in the findings table: filed as `{}`\n",
                self.id,
                FindingStatus::Open.word()
            ));
        }
        if let Some(tree) = &self.kept {
            out.push_str(&format!("  tree kept at {}\n", tree.display()));
        }
        out.push_str(&format!("  recorded for {} @ {}\n", self.id, self.sha));
        if !self.said.is_empty() {
            out.push_str(&self.said);
        }
        out
    }
}

/// Run one finding's repro on one sha and record what it said.
///
/// The `Err` of this function is a refusal, and a refusal has run nothing and written nothing:
/// every check that can say "this cannot be answered here" is made before the first write, and
/// the one thing a refusal must never do is fall back to running the repro here.
fn verify(v: Verify) -> Result<Ran, String> {
    let repo = resolve_repo(v.repo.as_deref())?;
    let sha = resolve_sha(&repo, &v.sha)?;
    let repro = repro_path(&v.id);
    if !is_in_tree(&repo, &sha, &repro)? {
        return Err(format!(
            "{repro} is not in {} at `{}`: `{}` has no repro at that version, so there is \
             nothing to run and no run to record",
            repo.display(),
            v.sha,
            v.id
        ));
    }
    // Opened before the VM is asked for: a store that will not take the verdict is a refusal in
    // milliseconds, not one discovered after a boot.
    let store = open_store(v.store.as_deref())?;
    let bin = Doctor.ready().map_err(|why| {
        format!(
            "this machine cannot start a firecode VM: {why}. Nothing was run — the repro was NOT \
             run on this host — and nothing was recorded. Fix firecode here (`firecode doctor`), \
             or run this verb on a box that has it."
        )
    })?;
    // The first write of the run, after everything that could refuse has refused.
    let filed = ensure_finding(&store, &v.id)?;
    let run_id = run_id(&v.id);
    let tree = Tree::checkout(&repo, &sha, &run_id, v.keep)?;
    let line = vm_line(&bin, &session(&v.id), &tree.dir, &repro_step(&repro));
    let (verdict, how, said) = match run_bounded(
        Path::new("/bin/sh"),
        &["-c".to_string(), line],
        v.timeout,
    ) {
        Ended::TimedOut => (
            EvidenceVerdict::Error,
            format!(
                "the VM did not answer within {}s, so neither way is established",
                v.timeout.as_secs()
            ),
            String::new(),
        ),
        // Not a verdict either: there was no run to have an answer about.
        Ended::Unstartable(e) => {
            return Err(format!(
                "the VM could not be started: {e}. Nothing was run, and nothing was recorded."
            ));
        }
        Ended::Answered(o) => {
            let code = o.status.code().unwrap_or(-1);
            let mut bytes = o.stdout;
            bytes.extend_from_slice(&o.stderr);
            let text = String::from_utf8_lossy(&bytes).into_owned();
            match repro_exit(&text) {
                Some(0) => (
                    EvidenceVerdict::NotReproduced,
                    "the repro exited 0: the bug is not in this version".into(),
                    String::new(),
                ),
                Some(rc) => (
                    EvidenceVerdict::Reproduced,
                    format!("the repro exited {rc}: the bug is in this version"),
                    said(&text),
                ),
                None => (
                    EvidenceVerdict::Error,
                    format!(
                        "the VM answered with exit {code} and no answer from {repro}, so it never \
                         ran it"
                    ),
                    said(&text),
                ),
            }
        }
    };
    // The VM was started for this one tree and nothing else will read it, so it is discarded the
    // way the gate discards its own. A Mac's `firecode sh` is a throwaway layer and leaves nothing.
    if cfg!(not(target_os = "macos")) {
        let _ = run_bounded(
            &bin,
            &[
                "down".to_string(),
                "--discard".to_string(),
                "--project".to_string(),
                tree.dir.display().to_string(),
            ],
            Duration::from_secs(60),
        );
    }
    store
        .add_finding_evidence(
            &v.id,
            &FindingEvidence {
                sha: sha.clone(),
                verdict,
                run_id: Some(run_id.clone()),
                at_ms: lifecycle::now_ms(),
            },
        )
        .map_err(|e| {
            format!("the run answered and the verdict could not be recorded in the store: {e}")
        })?;
    Ok(Ran {
        id: v.id,
        sha,
        run_id,
        verdict,
        how,
        said,
        filed,
        kept: v.keep.then(|| tree.dir.clone()),
    })
}

/// The repository the repro is read from: `--repo`, or the one this command was typed in.
fn resolve_repo(explicit: Option<&Path>) -> Result<PathBuf, String> {
    let from = match explicit {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("no current directory: {e}"))?,
    };
    let top = git::git(&from, &["rev-parse", "--show-toplevel"]).map_err(|_| {
        format!(
            "{} is not inside a git repository, so there is no tree to read a repro out of \
             (`--repo PATH` names one)",
            from.display()
        )
    })?;
    Ok(PathBuf::from(top.trim()))
}

/// The version as a full commit id. The evidence row is keyed by it, so `--sha main` and the sha
/// `main` points at are the same version of the same question in the table.
fn resolve_sha(repo: &Path, sha: &str) -> Result<String, String> {
    let out = git::git(
        repo,
        &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
    )
    .map_err(|_| format!("`{sha}` is not a commit in {}", repo.display()))?;
    let full = out.trim().to_string();
    if full.len() < 40 || !full.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "`{sha}` did not resolve to a commit in {}",
            repo.display()
        ));
    }
    Ok(full)
}

/// The path a finding's repro has, whether or not it is there.
fn repro_path(id: &str) -> String {
    format!("{REPRO_DIR}/{id}/repro.sh")
}

/// Whether that path is in the tree at that sha, asked of git without checking anything out.
fn is_in_tree(repo: &Path, sha: &str, path: &str) -> Result<bool, String> {
    match git::git(repo, &["cat-file", "-e", &format!("{sha}:{path}")]) {
        Ok(_) => Ok(true),
        // git's own words for "not in that commit", as opposed to a repository that cannot be
        // read at all: the second is not an answer about the finding.
        Err(e) if e.contains("does not exist") => Ok(false),
        Err(e) => Err(format!(
            "could not ask {} whether {path} is in `{sha}`: {e}",
            repo.display()
        )),
    }
}

/// The store the verdict goes into: `--store`, else the one the launcher named, else this box's
/// data directory. The findings tables are the shared file's whatever key the set is opened by,
/// so a directory opens the SET — the way `gc`'s acts do — and a file opens as the one store it is.
fn open_store(explicit: Option<&Path>) -> Result<Store, String> {
    let target = match explicit {
        Some(p) => p.to_path_buf(),
        None => match std::env::var_os("LETIBOT_STORE") {
            Some(s) if !s.is_empty() => PathBuf::from(s),
            _ => lifecycle::data_dir(),
        },
    };
    let opened = if target.is_dir() {
        Store::open_set_existing(&target, STORE_KEY)
    } else {
        Store::open(&target)
    };
    opened.map_err(|e| {
        format!(
            "could not open the findings store at {}: {e}",
            target.display()
        )
    })
}

/// The finding's row, filed as `open` when the table does not carry it yet. Its repro script in
/// the tree is what says it is a finding; the table is what says anybody has been keeping score.
fn ensure_finding(store: &Store, id: &str) -> Result<bool, String> {
    if store
        .finding(id)
        .map_err(|e| format!("could not read the findings table: {e}"))?
        .is_some()
    {
        return Ok(false);
    }
    let now = lifecycle::now_ms();
    store
        .put_finding(&FindingRow {
            id: id.to_string(),
            status: FindingStatus::Open,
            upstream: None,
            created_ms: now,
            updated_ms: now,
            evidence: Vec::new(),
        })
        .map_err(|e| format!("could not file finding `{id}`: {e}"))?;
    Ok(true)
}

/// The checkout the VM runs over: a detached worktree of the caller's repository under a scratch
/// directory, gone when the run ends unless `--keep` said otherwise.
struct Tree {
    repo: PathBuf,
    dir: PathBuf,
    scratch: PathBuf,
    keep: bool,
}

impl Tree {
    fn checkout(repo: &Path, sha: &str, run_id: &str, keep: bool) -> Result<Tree, String> {
        let scratch = std::env::temp_dir().join(format!("letibot-{run_id}"));
        let dir = scratch.join("tree");
        std::fs::create_dir_all(&scratch)
            .map_err(|e| format!("could not make {}: {e}", scratch.display()))?;
        git::git(
            repo,
            &["worktree", "add", "--detach", &dir.to_string_lossy(), sha],
        )
        .map_err(|e| format!("could not check `{sha}` out into {}: {e}", dir.display()))?;
        Ok(Tree {
            repo: repo.to_path_buf(),
            dir,
            scratch,
            keep,
        })
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        // `--force`: the repro wrote in it, which is what a repro is for. The verdict is the
        // record; the tree that produced it is not.
        if let Err(e) = git::git(
            &self.repo,
            &["worktree", "remove", "--force", &self.dir.to_string_lossy()],
        ) {
            eprintln!(
                "letibot findings: the checkout {} was left behind: {e}",
                self.dir.display()
            );
            return;
        }
        let _ = git::git(&self.repo, &["worktree", "prune"]);
        // A scratch directory that is already gone is the same answer as one this removed.
        match std::fs::remove_dir_all(&self.scratch) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => eprintln!(
                "letibot findings: {} was left behind: {e}",
                self.scratch.display()
            ),
            _ => {}
        }
    }
}

/// The step the VM runs: the finding's own repro, and its exit code said out loud on the way out.
fn repro_step(repro: &str) -> String {
    format!("sh {repro}; __rc=$?; echo \"{SENTINEL}=$__rc\"; exit \"$__rc\"")
}

/// The exit code the repro answered with, from the last sentinel in what the VM printed. `None`
/// is the case the sentinel exists for: the VM answered, and the repro did not.
fn repro_exit(text: &str) -> Option<i32> {
    text.lines().rev().find_map(|l| {
        l.trim()
            .strip_prefix(SENTINEL)
            .and_then(|r| r.strip_prefix('='))
            .and_then(|n| n.trim().parse().ok())
    })
}

/// Who started this VM, in the words firecode files a run under. A findings run is not a gate's
/// run, which is why the line is built here and not borrowed from `gate_firecode`.
fn session(id: &str) -> String {
    format!("findings-{}", id.to_ascii_lowercase())
}

/// The runner's id for one run, which `finding_evidence.run_id` carries: it names the firecode run
/// a person can go and look at. The millisecond and the pid separate two runs of one finding on one
/// box; the counter separates two runs in the same millisecond of one process.
fn run_id(id: &str) -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "findings-{}-{}-{}-{}",
        id.to_ascii_lowercase(),
        lifecycle::now_ms(),
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    )
}

/// The line that runs `step` in a VM over `dir`: a Mac mounts it read-only with a throwaway layer,
/// elsewhere `firecode run` sends the files and copies nothing back. The shape is the gate's
/// (`gate_firecode::launch_with_subject`); the stamp names this run's owner instead of a gate's,
/// and the owner is who gets to reap the VM.
fn vm_line(bin: &Path, session: &str, dir: &Path, step: &str) -> String {
    let stamp = Stamp::here(session, Purpose::Ephemeral).in_project(dir);
    let (bin, step, dir) = (
        sq(&bin.display().to_string()),
        sq(step),
        sq(&dir.display().to_string()),
    );
    format!(
        "if [ \"$(uname -s)\" = Darwin ]; then exec {bin} sh -c {step} {dir}; \
         else cd {dir} && exec {bin} run {} --project {dir} -- bash -c {step}; fi",
        stamp.flags().join(" "),
    )
}

/// One argument as one argument, to a shell.
fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The last lines of what the repro printed, so a verdict nobody expected is read without another
/// run. The full output goes with the kept tree, not with the verdict.
fn said(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty() && !l.starts_with(SENTINEL))
        .collect();
    let skip = lines.len().saturating_sub(TAIL_LINES);
    lines[skip..].iter().map(|l| format!("  | {l}\n")).collect()
}

/// The seven leading characters of a sha: enough to read a row, short enough to keep the line to
/// one line.
fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(args: &[&str]) -> Action {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    /// The one line the verb exists for, and the defaults it carries.
    #[test]
    fn verify_takes_an_id_and_a_sha_and_defaults_the_rest() {
        let Action::Verify(v) = line(&["verify", "R716", "--sha", "abc1234"]) else {
            panic!("that line is a verify");
        };
        assert_eq!(v.id, "R716");
        assert_eq!(v.sha, "abc1234");
        assert_eq!(v.repo, None);
        assert_eq!(v.store, None);
        assert_eq!(v.timeout, Duration::from_secs(30 * 60));
        assert!(!v.keep);
    }

    /// The sha is not optional: a verdict with no version under it is the claim the table exists
    /// to stop being.
    #[test]
    fn a_verify_without_a_sha_is_refused_by_name() {
        let bad = parse(&["verify".to_string(), "R716".to_string()]).unwrap_err();
        assert!(bad.contains("--sha"), "{bad}");
    }

    /// Every word that is not `verify` is refused rather than run, so `findings list` is a message
    /// and not a `verify` of a finding called `list`.
    #[test]
    fn only_verify_is_a_thing() {
        assert!(matches!(line(&[]), Action::Usage));
        for word in ["list", "show", "verify-all", "--all"] {
            let bad = parse(&[word.to_string()]).unwrap_err();
            assert!(bad.contains("verify"), "{word}: {bad}");
        }
    }

    /// The id becomes a path component, a shell word and a store key, so it is checked before any
    /// of those are built.
    #[test]
    fn a_finding_id_is_one_path_component() {
        for ok in ["R716", "R12a", "2026-11-16-x", "a_b.c-d"] {
            check_id(ok).expect(ok);
        }
        for bad in ["", "-", "..", "../etc", "a/b", "a b", "a'b", "--sha"] {
            assert!(check_id(bad).is_err(), "`{bad}` is not an id");
        }
    }

    /// A flag with nothing after it is a typo, not an empty value.
    #[test]
    fn a_flag_needs_its_value() {
        let bad =
            parse(&["verify".to_string(), "R1".to_string(), "--sha".to_string()]).unwrap_err();
        assert!(bad.contains("--sha"), "{bad}");
        assert!(
            parse(&[
                "verify".to_string(),
                "R1".to_string(),
                "--sha".to_string(),
                "x".to_string(),
                "--timeout".to_string(),
                "5x".to_string(),
            ])
            .is_err()
        );
    }

    /// The step runs the finding's own script and says its exit code out loud, because the
    /// runner's own exit code is firecode's business.
    #[test]
    fn the_step_carries_the_repro_and_its_exit_code() {
        let step = repro_step("docs/review/R1/repro.sh");
        assert!(step.starts_with("sh docs/review/R1/repro.sh"), "{step}");
        assert_eq!(
            repro_exit(&format!("noise\n{SENTINEL}=3\nmore")),
            Some(3),
            "the sentinel is read from the middle of the output"
        );
        assert_eq!(repro_exit("nothing here"), None);
        assert_eq!(repro_exit(&format!("{SENTINEL}=0")), Some(0));
    }

    /// The VM is stamped as a findings run and ephemeral, and it is pointed at the tree it is to
    /// work in — the same two arms the gate's line has, for the same reason.
    #[test]
    fn the_launch_line_is_a_findings_run_over_the_tree() {
        let line = vm_line(
            Path::new("/usr/local/bin/firecode"),
            &session("R716"),
            Path::new("/tmp/letibot-findings-r716-1-2/tree"),
            "sh docs/review/R716/repro.sh",
        );
        assert!(line.contains("Darwin"), "{line}");
        assert!(line.contains("--purpose ephemeral"), "{line}");
        assert!(
            line.contains(&format!("letibot:findings-r716:{}", std::process::id())),
            "stamped as this process's findings run: {line}"
        );
        assert!(
            line.contains("/tmp/letibot-findings-r716-1-2/tree"),
            "{line}"
        );
        assert!(line.contains("sh docs/review/R716/repro.sh"), "{line}");
    }

    /// A path with a quote in it is still one argument, on both arms of the line.
    #[test]
    fn a_tree_with_a_quote_stays_one_path() {
        let line = vm_line(
            Path::new("/bin/firecode"),
            "findings-r1",
            Path::new("/tmp/it's a tree"),
            "sh repro.sh",
        );
        assert!(line.contains("/tmp/it'\\''s a tree"), "{line}");
    }

    /// The run id says which finding and which run, and two runs never share one.
    #[test]
    fn run_ids_are_one_per_run() {
        let a = run_id("R716");
        assert!(a.starts_with("findings-r716-"), "{a}");
        assert_ne!(a, run_id("R716"), "two runs of one finding are two rows");
        assert_ne!(a, run_id("R717"));
    }

    /// The repro's own words, last first and without the sentinel the step printed.
    #[test]
    fn the_said_tail_is_the_last_lines_and_no_sentinel() {
        let text = (0..40)
            .map(|i| format!("line {i}\n"))
            .chain([format!("{SENTINEL}=1\n")])
            .collect::<String>();
        let tail = said(&text);
        assert_eq!(tail.lines().count(), TAIL_LINES, "{tail}");
        assert!(tail.contains("line 39"), "{tail}");
        assert!(!tail.contains("line 19\n"), "{tail}");
        assert!(!tail.contains(SENTINEL), "{tail}");
        assert!(said("").is_empty());
    }
}
