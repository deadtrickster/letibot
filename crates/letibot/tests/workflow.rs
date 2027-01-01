//! `letibot workflow` whole: the example guest compiled to wasm, run by the real binary with its
//! steps in processes of their own, and read back from the journal, the listing and the board.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use letibot_testenv::TempDir;
use letibot_tokencore::store::{Store, TodoStatus};

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/repo-facts")
}

/// The example's module, built once per test binary the way `crates/builtins` builds a guest.
fn module() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("repo-facts");
        let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .current_dir(example())
            .args(["build", "--offline", "--locked", "--release"])
            .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
            .arg(&target)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "the example did not build: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        target.join("wasm32-unknown-unknown/release/repo_facts.wasm")
    })
}

struct Box_ {
    home: TempDir,
}

impl Box_ {
    fn new(tag: &str) -> Box_ {
        let b = Box_ {
            home: TempDir::new(tag),
        };
        std::fs::create_dir_all(b.store()).unwrap();
        std::fs::create_dir_all(b.repo()).unwrap();
        b
    }
    /// Not the data directory: a store that was moved is where the runs and their board go.
    fn store(&self) -> PathBuf {
        self.home.path().join("store")
    }
    fn repo(&self) -> PathBuf {
        self.home.path().join("repo")
    }
    fn command(&self, program: &str) -> Command {
        let mut c = letibot_testenv::command(program);
        c.current_dir(self.repo())
            .env("HOME", self.home.path())
            .env("XDG_DATA_HOME", self.home.path().join("data"))
            .env("XDG_CONFIG_HOME", self.home.path().join("config"))
            .env("LETIBOT_STORE", self.store())
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for (k, v) in [("NAME", "t"), ("EMAIL", "t@example.invalid")] {
            c.env(format!("GIT_AUTHOR_{k}"), v)
                .env(format!("GIT_COMMITTER_{k}"), v);
        }
        c
    }
    fn git(&self, args: &[&str]) -> String {
        let out = self.command("git").args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
    fn workflow(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_letibot-multi"))
            .arg("workflow")
            .args(args)
            .output()
            .expect("the multicall runs")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn the_example_workflow_runs_from_wasm_to_a_result_a_journal_and_a_board() {
    let b = Box_::new("wf-e2e");
    b.git(&["init", "-q"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "two"]);
    let store = Store::open_set(&b.store(), "000000000000").unwrap();
    let wasm = module().display().to_string();
    let manifest = example().join("workflow.toml").display().to_string();

    let out = b.workflow(&["run", "--manifest", &manifest, &wasm]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let facts: serde_json::Value = serde_json::from_slice(&out.stdout).expect("a JSON result");
    assert_eq!(
        facts,
        serde_json::json!({"head": b.git(&["rev-parse", "HEAD"]), "commits": 2, "clean": true})
    );

    let listed = b.workflow(&["ls", "--json"]);
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("a listing");
    let run = &listed["runs"][0];
    assert_eq!(
        (&run["state"], &run["steps"], &run["steps_ended"]),
        (&"done".into(), &3.into(), &3.into()),
        "{listed}"
    );

    let boards = store.seat_boards().unwrap();
    let (_, rows) = boards
        .iter()
        .find(|(seat, _)| seat.ends_with("/workflows"))
        .expect("the workflows' board");
    assert_eq!(rows.len(), 4, "the run and its three steps: {rows:?}");
    assert!(rows.iter().all(|r| r.status == TodoStatus::Completed));
    let edges = |key: &str| {
        rows.iter()
            .find(|r| r.content.contains(&format!(" / {key}")))
            .map(|r| r.needs.len())
    };
    assert_eq!(
        (edges("head"), edges("commits"), edges("changes")),
        (Some(0), Some(1), Some(1))
    );

    // Taken up again, an ended run answers from its journal.
    let id = run["run"].as_str().unwrap();
    let again = b.workflow(&["resume", id]);
    assert_eq!(text(&again.stdout), text(&out.stdout));
}

#[test]
fn a_failing_step_fails_the_run_and_a_run_without_a_manifest_does_not_start() {
    let b = Box_::new("wf-e2e-red");
    let wasm = module().display().to_string();
    let bare = b.workflow(&["run", &wasm]);
    assert_eq!(bare.status.code(), Some(2), "{}", text(&bare.stderr));
    assert!(
        text(&bare.stderr).contains("workflow.toml"),
        "{}",
        text(&bare.stderr)
    );

    // No repository in the folder: git's own words reach the person.
    let manifest = example().join("workflow.toml").display().to_string();
    let red = b.workflow(&["run", "--manifest", &manifest, &wasm]);
    assert_eq!(red.status.code(), Some(1), "{}", text(&red.stderr));
    assert!(red.stdout.is_empty());
    assert!(
        text(&red.stderr).contains("`head` exited 128"),
        "{}",
        text(&red.stderr)
    );
}

/// A workflow named rather than pointed at: `install` puts the module and its manifest in the box's
/// library, and `run NAME` finds them with no path in sight.
#[test]
fn a_workflow_is_installed_once_and_then_runs_by_its_name() {
    let b = Box_::new("wf-e2e-name");
    b.git(&["init", "-q"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    // What a person with a toolchain leaves behind: the built module, and the manifest that names it.
    let src = b.home.path().join("built");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::copy(module(), src.join("repo-facts.wasm")).unwrap();
    std::fs::copy(example().join("workflow.toml"), src.join("workflow.toml")).unwrap();

    let in_ = b
        .store()
        .join("workflows/library/repo-facts/repo-facts.wasm");
    let out = b.workflow(&["install", &src.display().to_string()]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(in_.is_file(), "{}", text(&out.stdout));
    assert!(
        b.store()
            .join("workflows/library/repo-facts/workflow.toml")
            .is_file(),
        "the grant travels with the module"
    );

    let by_name = b.workflow(&["run", "repo-facts"]);
    assert!(by_name.status.success(), "{}", text(&by_name.stderr));
    let facts: serde_json::Value = serde_json::from_slice(&by_name.stdout).expect("a JSON result");
    assert_eq!(facts["commits"], serde_json::json!(1));

    // A name nothing holds is refused as a name, with the places it looked.
    let none = b.workflow(&["run", "no-such-workflow"]);
    assert_eq!(none.status.code(), Some(2), "{}", text(&none.stderr));
    assert!(
        text(&none.stderr).contains("no workflow `no-such-workflow`"),
        "{}",
        text(&none.stderr)
    );

    // A folder with a manifest and no built module says which is missing, rather than running.
    let unbuilt = b.home.path().join("workflows").join("unbuilt");
    std::fs::create_dir_all(&unbuilt).unwrap();
    std::fs::write(
        unbuilt.join("workflow.toml"),
        "name = \"unbuilt\"\n[grant]\nexec = []\n",
    )
    .unwrap();
    let missing = b
        .command(env!("CARGO_BIN_EXE_letibot-multi"))
        .arg("workflow")
        .args(["run", "unbuilt"])
        .env("LETIBOT_WORKFLOWS", unbuilt.parent().unwrap())
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2), "{}", text(&missing.stderr));
    assert!(
        text(&missing.stderr).contains("no built module"),
        "{}",
        text(&missing.stderr)
    );
}

/// `cargo build --target wasm32-unknown-unknown` names the module after the CRATE, which cannot hold
/// a `-`: a person who built `branch-triage` and copied what cargo left has `branch_triage.wasm` in
/// the folder. Reading only `branch-triage.wasm` makes the shipped workflow unrunnable everywhere it
/// was built by hand.
#[test]
fn a_module_built_under_the_underscored_name_is_found() {
    let b = Box_::new("wf-underscore");
    b.git(&["init", "-q"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let workflows = b.home.path().join("workflows");
    let built = workflows.join("wf-under");
    std::fs::create_dir_all(&built).unwrap();
    std::fs::copy(module(), built.join("wf_under.wasm")).unwrap();
    std::fs::write(
        built.join("workflow.toml"),
        "name = \"wf-under\"\n[grant]\nexec = [\"git\"]\n",
    )
    .unwrap();

    let by_name = b
        .command(env!("CARGO_BIN_EXE_letibot-multi"))
        .arg("workflow")
        .args(["run", "wf-under"])
        .env("LETIBOT_WORKFLOWS", &workflows)
        .output()
        .unwrap();
    assert!(by_name.status.success(), "{}", text(&by_name.stderr));
    let facts: serde_json::Value = serde_json::from_slice(&by_name.stdout).expect("a JSON result");
    assert_eq!(facts["commits"], serde_json::json!(1));

    // `install` reads the same folder, so it finds the same file and files it under the name the
    // manifest gives, which is the name `run` looks for.
    let into = b.store().join("workflows/library/wf-under/wf-under.wasm");
    let installed = b.workflow(&["install", &built.display().to_string()]);
    assert!(installed.status.success(), "{}", text(&installed.stderr));
    assert!(into.is_file(), "{}", text(&installed.stdout));
}

/// A run that takes an hour is the one a person watches from another window, and to do that they
/// need the id before the first step, on the channel that is not the result. `run <id>` is the line
/// `watch` and `resume` take.
#[test]
fn a_run_says_which_run_it_is_before_anything_else() {
    let b = Box_::new("wf-id-first");
    b.git(&["init", "-q"]);
    b.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let wasm = module().display().to_string();
    let manifest = example().join("workflow.toml").display().to_string();

    let out = b.workflow(&["run", "--manifest", &manifest, &wasm]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let listed: serde_json::Value =
        serde_json::from_slice(&b.workflow(&["ls", "--json"]).stdout).unwrap();
    let id = listed["runs"][0]["run"].as_str().unwrap();
    let first = text(&out.stderr)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    assert_eq!(first, format!("run {id}"), "{}", text(&out.stderr));
}

/// The driver killed with a step running: the step finishes on its own, and `resume` reads its
/// result instead of running it again.
#[test]
fn a_killed_driver_loses_no_step_and_repeats_none() {
    let b = Box_::new("wf-e2e-kill");
    let bin = b.home.path().join("bin");
    let calls = b.home.path().join("calls");
    std::fs::create_dir_all(&bin).unwrap();
    // `git` that writes down each call and is slow at the one the driver is killed under.
    let fake = bin.join("git");
    let script = format!(
        "#!/bin/sh\necho \"$1\" >> '{}'\ncase $1 in\nrev-parse) echo abc ;;\n\
         rev-list) sleep 2; echo 7 ;;\nesac\n",
        calls.display()
    );
    // Written by a process of its own: a child another test forks would hold this one's write
    // descriptor, and the exec would answer `ETXTBSY`.
    let wrote = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg(&script)
        .arg(&fake)
        .status()
        .unwrap();
    assert!(wrote.success());
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let workflow = |args: &[&str]| {
        let mut c = b.command(env!("CARGO_BIN_EXE_letibot-multi"));
        c.env("PATH", &path).arg("workflow").args(args);
        c
    };
    let called = |what: &str| {
        let all = std::fs::read_to_string(&calls).unwrap_or_default();
        all.lines().filter(|l| *l == what).count()
    };
    let wasm = module().display().to_string();
    let manifest = example().join("workflow.toml").display().to_string();

    let mut driver = workflow(&["run", "--manifest", &manifest, &wasm])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let asked = std::time::Instant::now();
    while called("rev-list") == 0 {
        assert!(asked.elapsed().as_secs() < 60, "the slow step never began");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    driver.kill().unwrap();
    driver.wait().unwrap();

    let listed = workflow(&["ls", "--json"]).output().unwrap();
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed["runs"][0]["state"], "interrupted", "{listed}");
    let id = listed["runs"][0]["run"].as_str().unwrap();
    let out = workflow(&["resume", id]).output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let facts: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        facts,
        serde_json::json!({"head": "abc", "commits": 7, "clean": true})
    );
    for step in ["rev-parse", "rev-list", "status"] {
        assert_eq!(called(step), 1, "`{step}` ran once");
    }
}

/// A script, written by a process of its own: a child another test forks would hold this one's
/// write descriptor, and the exec of the file would answer `ETXTBSY`.
fn script(at: &Path, body: &str) {
    let wrote = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg(body)
        .arg(at)
        .status()
        .unwrap();
    assert!(wrote.success(), "writing {}", at.display());
}

/// Three rows the way `ledger.py list --unreviewed --json` prints them: what can still be lost, a
/// worktree whose `ref`, `newest_date` and `unlanded_by_subject` the scan writes as `null` (99 of
/// the real ledger's rows have one, and a run that could not read a null would stop before it
/// reviewed anything), and one the fake engine answers wrongly on purpose. `"verdict": null` is
/// what the fake ledger greps for.
const ROWS: &str = concat!(
    "{\"id\": \"r/r:branch:lost\", \"repo\": \"r/r\", \"repo_path\": \"/nowhere\", \"kind\": \"branch\", \"ref\": \"pk/lost\", \"sha\": \"aaa1111\", \"scan_class\": \"LOST RISK\", \"newest_date\": \"2026-11-02\", \"unlanded_by_subject\": 3, \"subjects\": [\"a thing nobody saved\"], \"pushed_where\": [], \"verdict\": null}\n",
    "{\"id\": \"r/r:branch:old\", \"repo\": \"r/r\", \"repo_path\": \"/nowhere\", \"kind\": \"worktree\", \"ref\": null, \"sha\": \"bbb2222\", \"scan_class\": \"STALE\", \"newest_date\": null, \"unlanded_by_subject\": null, \"subjects\": [\"an old branch\"], \"pushed_where\": [\"origin\"], \"verdict\": null}\n",
    "{\"id\": \"r/r:branch:bad\", \"repo\": \"r/r\", \"repo_path\": \"/nowhere\", \"kind\": \"branch\", \"ref\": \"pk/bad\", \"sha\": \"ccc3333\", \"scan_class\": \"PUSHED NOT MERGED\", \"newest_date\": \"2026-12-01\", \"unlanded_by_subject\": 2, \"subjects\": [\"answered wrongly\"], \"pushed_where\": [\"origin\"], \"verdict\": null}\n",
);

/// The ledger's review shape, as the real file writes it: a `$ref` to the verdict list in the same
/// document, and `additionalProperties: false`. The reviewer is not asked for `reviewed_by` or
/// `reviewed_at`: `set --by` names who decided, and the ledger's own clock says when.
const REVIEW_SCHEMA: &str = r##"{
  "$defs": {
    "verdict": { "enum": ["landed", "superseded", "keep", "salvage", "drop"] },
    "review": {
      "type": "object",
      "required": ["verdict", "reason", "evidence", "reviewed_by", "reviewed_at"],
      "properties": {
        "verdict": { "$ref": "#/$defs/verdict" },
        "reason": { "type": "string" },
        "evidence": { "type": "string" },
        "reviewed_by": { "type": "string" },
        "reviewed_at": { "type": "string" }
      },
      "additionalProperties": false
    }
  }
}
"##;

/// The shipped reviewer against a ledger that is a script and an engine that is a script: the
/// flags, the order, the bound of two reviewers at a time, one verdict refused for its shape, the
/// md rewritten after every write, and a second run that asks only what is left. No model is asked
/// anything here.
#[test]
fn branch_triage_reviews_rows_against_a_fake_ledger_and_a_fake_engine() {
    let b = Box_::new("wf-triage");
    let ledger = b.home.path().join("ledger");
    let bin = b.home.path().join("bin");
    std::fs::create_dir_all(&ledger).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let writes = b.home.path().join("writes");
    let sessions = b.home.path().join("sessions");
    std::fs::write(ledger.join("ledger.schema.json"), REVIEW_SCHEMA).unwrap();
    std::fs::write(ledger.join("ledger.jsonl"), ROWS).unwrap();

    // `python3` with the ledger's four commands. Like the real one it is called as
    // `python3 <script> <command> …`, so the script name is shifted off before the command is read.
    let python = format!(
        "#!/bin/sh\nL='{}'\nW='{}'\nS='{}'\nshift # the script name, the way python3 takes it\ncmd=$1; shift\ncase \"$cmd\" in\n  schema) cat \"$S\" ;;\n  list) grep '\"verdict\": null' \"$L\" || true ;;\n  set)\n    sed -i \"\\#$1#s#\\\"verdict\\\": null#\\\"verdict\\\": \\\"$3\\\"#\" \"$L\"\n    echo \"set $1 $3 $9\" >> \"$W\"\n    ;;\n  md) echo \"md $2\" >> \"$W\"; echo \"wrote $2.md\" ;;\n  *) echo \"the fake ledger was asked for `$cmd`\" >&2; exit 2 ;;\nesac\n",
        ledger.join("ledger.jsonl").display(),
        writes.display(),
        ledger.join("ledger.schema.json").display()
    );
    // A session that answers a review and writes down the time it was running. The row whose ref is
    // `bad` is answered with a verdict the schema does not allow.
    let reviewer = format!(
        "#!/bin/sh\nS='{}'\necho \"start $$\" >> \"$S\"\nbad=\ncase \"$*\" in *':branch:bad'*) bad=1 ;; esac\nsum=\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --summary-json ]; then sum=$2; shift 2; else shift; fi\ndone\nprintf '{{\"session\":\"s-fake-%s\",\"status\":0}}\n' \"$$\" > \"$sum\"\nsleep 1\necho \"end $$\" >> \"$S\"\nif [ -n \"$bad\" ]; then\n  printf '{{\"verdict\":\"stale\",\"reason\":\"no longer relevant\",\"evidence\":\"none\"}}\n'\nelse\n  printf '{{\"verdict\":\"landed\",\"reason\":\"the work is on main\",\"evidence\":\"git log -1 aaa1111\"}}\n'\nfi\n",
        sessions.display()
    );
    script(&bin.join("python3"), &python);
    script(&bin.join("reviewer"), &reviewer);
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();

    // The module and its grant, where a person would leave them after building.
    let built = b.home.path().join("built");
    std::fs::create_dir_all(&built).unwrap();
    std::fs::copy(triage_module(), built.join("branch-triage.wasm")).unwrap();
    std::fs::copy(
        triage_src().join("workflow.toml"),
        built.join("workflow.toml"),
    )
    .unwrap();
    let wasm = built.join("branch-triage.wasm").display().to_string();
    let file = ledger.join("ledger.jsonl").display().to_string();
    let run = || {
        b.command(env!("CARGO_BIN_EXE_letibot-multi"))
            .env("PATH", &path)
            .env("LETIBOT_LAUNCHER", bin.join("reviewer"))
            .arg("workflow")
            .args(["run", &wasm])
            .args(["--ledger", &file])
            .args(["--repo", "r/r", "--max", "2", "--model", "deepseek"])
            .output()
            .unwrap()
    };

    let out = run();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let done: serde_json::Value = serde_json::from_slice(&out.stdout).expect("a JSON result");
    // The run the window view is drawn for, taken now: a second run below takes the top of `ls`.
    let listed: serde_json::Value =
        serde_json::from_slice(&b.workflow(&["ls", "--json"]).stdout).unwrap();
    let first = listed["runs"][0]["run"].as_str().unwrap().to_string();
    assert_eq!(done["unreviewed"], serde_json::json!(3), "{done}");
    assert_eq!(done["at_once"], serde_json::json!(2));
    assert_eq!(done["model"], serde_json::json!("deepseek"));
    let reviewed = done["reviewed"].as_array().unwrap();
    assert_eq!(reviewed.len(), 2, "{done}");
    assert_eq!(
        reviewed[0]["id"],
        serde_json::json!("r/r:branch:lost"),
        "what can still be lost is read first"
    );
    assert_eq!(reviewed[1]["id"], serde_json::json!("r/r:branch:old"));
    assert!(
        reviewed[0]["session"]
            .as_str()
            .unwrap()
            .starts_with("s-fake-"),
        "the row says which session decided it: {done}"
    );
    let skipped = done["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{done}");
    assert_eq!(skipped[0]["id"], serde_json::json!("r/r:branch:bad"));
    let why = skipped[0]["why"].as_str().unwrap();
    assert!(
        why.contains("answered the wrong shape") && why.contains("the answer.verdict"),
        "the ledger's own shape refused it: {why}"
    );

    // One write and one md per reviewed row, alternating: the document a person reads is never a
    // batch behind the record. The refused row is not written at all, and every write says which
    // run wrote it.
    let writes_now = std::fs::read_to_string(&writes).unwrap();
    let lines: Vec<&str> = writes_now.lines().collect();
    assert_eq!(lines.len(), 4, "{writes_now}");
    assert!(
        lines[0].starts_with("set r/r:branch:lost landed workflow:"),
        "{}",
        lines[0]
    );
    assert_eq!(lines[1], "md r/r");
    assert!(
        lines[2].starts_with("set r/r:branch:old landed workflow:"),
        "{}",
        lines[2]
    );
    assert_eq!(lines[3], "md r/r");

    // At most `--max` reviewers ran at a time, and two really did run beside each other.
    let log = std::fs::read_to_string(&sessions).unwrap();
    let (mut live, mut peak) = (0usize, 0usize);
    for line in log.lines() {
        live += usize::from(line.starts_with("start"));
        live -= usize::from(line.starts_with("end"));
        peak = peak.max(live);
    }
    assert_eq!(live, 0, "every reviewer ended: {log}");
    assert_eq!(log.matches("start").count(), 3, "{log}");
    assert_eq!(peak, 2, "two at a time, never three: {log}");

    // A second run reads the ledger again. What is reviewed is not asked about again; only the row
    // that was refused is put to a session, and nothing is written twice.
    let again = run();
    assert!(again.status.success(), "{}", text(&again.stderr));
    let again: serde_json::Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(again["unreviewed"], serde_json::json!(1), "{again}");
    assert!(again["reviewed"].as_array().unwrap().is_empty(), "{again}");
    assert_eq!(
        std::fs::read_to_string(&writes).unwrap(),
        writes_now,
        "the second run wrote nothing"
    );

    // And the plain-window view says where the run stands, one line per step — the run that read
    // the three rows, not the one that followed it and saw only the refused one.
    let seen = b.workflow(&["watch", &first, "--once"]);
    assert!(seen.status.success(), "{}", text(&seen.stderr));
    let view = text(&seen.stdout);
    assert!(view.contains("branch-triage"), "{view}");
    assert!(view.contains("r/r:branch:lost"), "one line per row: {view}");
    assert!(view.contains("deepseek"), "which door answered: {view}");
    assert!(view.contains("failed"), "the refused row is said: {view}");
    let raw = b.workflow(&["watch", &first, "--once", "--json"]);
    let raw: serde_json::Value = serde_json::from_slice(&raw.stdout).unwrap();
    assert_eq!(raw["state"], serde_json::json!("done"), "{raw}");
    assert!(
        raw["nodes"][0]["started_ms"].is_number(),
        "a node carries the time its own attempt began: {raw}"
    );
    let listed: serde_json::Value =
        serde_json::from_slice(&b.workflow(&["ls", "--json"]).stdout).unwrap();
    assert_ne!(
        listed["runs"][0]["run"].as_str().unwrap(),
        first.as_str(),
        "the second run is a run of its own: {listed}"
    );
}

/// A watcher reads; it does not drive. The driver holds the run's lock for as long as it drives, so
/// a `watch` that asked for that lock could only ever read a run that had already stopped — which is
/// never the one a person is looking at, and the first real run of branch-triage (12-31) could not
/// be watched at all.
#[test]
fn watch_reads_a_run_that_another_process_is_driving() {
    let b = Box_::new("wf-watch-live");
    let bin = b.home.path().join("bin");
    let calls = b.home.path().join("calls");
    std::fs::create_dir_all(&bin).unwrap();
    // `git` that writes down each call and is slow at the middle one, so the run is provably in a
    // step, with its lock held, at the moment the watcher reads it.
    script(
        &bin.join("git"),
        &format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\ncase $1 in\nrev-parse) echo abc ;;\n\
             rev-list) sleep 5; echo 7 ;;\nesac\n",
            calls.display()
        ),
    );
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    // `watch` draws the run's progress file, and it is the grant that names that file.
    let manifest = b.home.path().join("watched.toml");
    std::fs::write(
        &manifest,
        "name = \"repo-facts\"\n[grant]\nexec = [\"git\"]\nprogress = \"progress.json\"\n",
    )
    .unwrap();
    let wasm = module().display().to_string();

    let mut driver = b
        .command(env!("CARGO_BIN_EXE_letibot-multi"))
        .env("PATH", &path)
        .arg("workflow")
        .args(["run", "--manifest", &manifest.display().to_string(), &wasm])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let began = std::time::Instant::now();
    while !std::fs::read_to_string(&calls)
        .unwrap_or_default()
        .contains("rev-list")
    {
        assert!(began.elapsed().as_secs() < 60, "the slow step never began");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let listed: serde_json::Value =
        serde_json::from_slice(&b.workflow(&["ls", "--json"]).stdout).unwrap();
    assert_eq!(listed["runs"][0]["state"], "running", "{listed}");
    let id = listed["runs"][0]["run"].as_str().unwrap().to_string();

    let seen = b.workflow(&["watch", &id, "--once"]);
    let view = text(&seen.stdout);
    let err = text(&seen.stderr);
    assert!(
        !err.contains("being driven by another process"),
        "a watcher does not ask for the driver's lock: {err}"
    );
    assert!(view.contains("running"), "the run is going: {view}");
    assert!(view.contains("commits"), "one line per step: {view}");
    // Running is neither done (0) nor stopped (3): `--once` on a run that is still going answers 4,
    // so a script cannot read "it stopped" out of a run that is merely not finished.
    assert_eq!(seen.status.code(), Some(4), "{view} | {err}");

    // And the watcher left the run alone: the driver drove it to its own end.
    let end = driver.wait().unwrap();
    assert!(end.success(), "the driver kept its run");
}

/// The workflow that ships is not the example, and nothing else builds it: this is where it is
/// checked that its source compiles for the module's target.
#[test]
fn the_shipped_workflow_builds_for_the_modules_target() {
    let built = triage_module();
    assert!(
        built.is_file(),
        "the module the name `branch-triage` finds: {}",
        built.display()
    );
}

/// The contract files of an audit folder, as `new-audit.sh` scaffolds them: a stage schema and a
/// fix schema that carry `$schema` and `title` at the root (which the host's checker does not
/// know), a context node nobody audits, one stage answered in the wrong shape, a cluster that
/// names no stage and one whose stage never answered. `publish.sh` and the engine both write the
/// one log, so the last line of it says what ran last.
const AUDIT_STAGES: &str = r#"{
  "brief_template": "Read the spec first. Your stage-id: {id}. Scope ({repo} at {sha}): {scope}.",
  "publish": {"id": "fake-audit"},
  "stages": [
    {"id": "client", "title": "Client", "audited": false},
    {"id": "s01-router", "title": "Router", "repo": "r/r", "sha": "abc1234", "scope": "src/router.rs"},
    {"id": "s02-ingest", "title": "Ingest", "repo": "r/r", "sha": "abc1234", "scope": "src/http.rs"},
    {"id": "s03-bad", "title": "Bad", "repo": "r/r", "sha": "abc1234", "scope": "src/bad.rs"}
  ]
}
"#;

const AUDIT_STAGE_SCHEMA: &str = r##"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "pipeline-audit stage report",
  "type": "object",
  "required": ["stage", "title", "summary", "blocks", "suspects"],
  "properties": {
    "stage": { "type": "string" },
    "title": { "type": "string" },
    "summary": { "type": "string" },
    "blocks": {
      "type": "array",
      "items": { "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } }
    },
    "suspects": {
      "type": "array",
      "items": {
        "type": "object",
        "required": ["title", "site", "severity"],
        "properties": {
          "title": { "type": "string" },
          "site": { "type": "string" },
          "severity": { "enum": ["high", "medium", "low"] }
        }
      }
    }
  }
}
"##;

const AUDIT_FIX_SCHEMA: &str = r##"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "pipeline-audit fix report",
  "type": "object",
  "required": ["cluster", "branch", "items"],
  "properties": {
    "cluster": { "type": "string" },
    "branch": { "type": "string" },
    "items": {
      "type": "array",
      "items": {
        "type": "object",
        "required": ["suspect", "stage", "status"],
        "properties": {
          "suspect": { "type": "string" },
          "stage": { "type": "string" },
          "status": { "enum": ["fixed", "not-real", "deferred", "needs-gpu"] }
        }
      }
    }
  }
}
"##;

const AUDIT_CLUSTERS: &str = r#"{
  "rule": "one cluster per code area",
  "clusters": [
    {"id": "fix-router", "stages": ["s01-router"], "files": ["src/router.rs"], "owner": "cc@dead", "ports": "29980-29989"},
    {"id": "fix-bad", "stages": ["s03-bad"], "files": ["src/bad.rs"], "owner": "cc@dead", "ports": "29990-29999"},
    {"id": "fix-merge", "stages": [], "files": ["src/all.rs"], "owner": "cc@dead", "ports": "none"}
  ]
}
"#;

/// The shipped audit workflow against a folder that is four JSON files and a `publish.sh`, and an
/// engine that is a script: the context node is not asked, one session per audited stage at most
/// `--max` at a time, the clusters gathered from the answers, one fix session per cluster that has
/// suspects and a plain word for the ones that do not, `publish.sh` last, and a finished run taken
/// up again that repeats nothing. No model is asked anything here.
#[test]
fn pipeline_audit_runs_the_stages_the_clusters_and_the_publish_against_a_fake_engine() {
    let b = Box_::new("wf-audit");
    let audit = b.home.path().join("audit");
    let bin = b.home.path().join("bin");
    std::fs::create_dir_all(&audit).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let log = b.home.path().join("log");
    std::fs::write(audit.join("stages.json"), AUDIT_STAGES).unwrap();
    std::fs::write(audit.join("stage.schema.json"), AUDIT_STAGE_SCHEMA).unwrap();
    std::fs::write(audit.join("clusters.json"), AUDIT_CLUSTERS).unwrap();
    std::fs::write(audit.join("fix.schema.json"), AUDIT_FIX_SCHEMA).unwrap();
    script(
        &audit.join("publish.sh"),
        &r#"#!/bin/sh
echo "publish $*" >> '@LOG@'
echo "published $2"
"#
        .replace("@LOG@", &log.display().to_string()),
    );
    // The engine: one line per start and one per end, so the bound is measured and not assumed.
    // The stage a cluster names is told which suspects it reported; a stage answered in the
    // wrong shape, and a fix session that mirrors its cluster's suspects back as fixed.
    let engine = r#"#!/bin/sh
L='@LOG@'
echo "start $$" >> "$L"
prompt="$*"
sum=
while [ "$#" -gt 0 ]; do
  if [ "$1" = --summary-json ]; then sum=$2; shift 2; else shift; fi
done
printf '{"session":"s-fake-%s","status":0}\n' "$$" > "$sum"
sleep 1
echo "end $$" >> "$L"
case "$prompt" in
  *fix-router*)
    printf '{"cluster":"fix-router","branch":"pk/fake","items":[{"suspect":"grows","stage":"s01-router","status":"fixed"}]}\n'
    ;;
  *s03-bad*)
    printf '{"stage":"s03-bad","title":"Bad","summary":"s","blocks":[],"suspects":[{"title":"x","site":"src/bad.rs:1","severity":"stale"}]}\n'
    ;;
  *s01-router*)
    printf '{"stage":"s01-router","title":"Router","summary":"s","blocks":[],"suspects":[{"title":"grows","site":"src/router.rs:10","severity":"high"},{"title":"leaks","site":"src/router.rs:20","severity":"low"}]}\n'
    ;;
  *s02-ingest*)
    printf '{"stage":"s02-ingest","title":"Ingest","summary":"s","blocks":[],"suspects":[{"title":"drifts","site":"src/http.rs:5","severity":"medium"}]}\n'
    ;;
  *)
    echo "the fake engine got a brief it does not know: $prompt" >&2
    exit 3
    ;;
esac
"#
    .replace("@LOG@", &log.display().to_string());
    script(&bin.join("engine"), &engine);

    // The module and its grant, where a person would leave them after building.
    let built = b.home.path().join("built");
    std::fs::create_dir_all(&built).unwrap();
    std::fs::copy(audit_module(), built.join("pipeline-audit.wasm")).unwrap();
    std::fs::copy(
        audit_src().join("workflow.toml"),
        built.join("workflow.toml"),
    )
    .unwrap();
    let wasm = built.join("pipeline-audit.wasm").display().to_string();
    let dir = audit.display().to_string();
    let run = |extra: &[&str]| {
        b.command(env!("CARGO_BIN_EXE_letibot-multi"))
            .env("LETIBOT_LAUNCHER", bin.join("engine"))
            .arg("workflow")
            .args([
                "run",
                wasm.as_str(),
                "--audit",
                dir.as_str(),
                "--max",
                "2",
                "--model",
                "deepseek",
            ])
            .args(extra)
            .output()
            .unwrap()
    };

    // A word the workflow does not know is said before a file is read or a session asked for.
    let typo = run(&["--no-such-flag"]);
    assert_eq!(typo.status.code(), Some(1), "{}", text(&typo.stderr));
    let said = text(&typo.stderr);
    assert!(said.contains("--no-such-flag"), "{said}");
    assert!(said.contains("--no-fix"), "it says what it takes: {said}");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap_or_default(),
        "",
        "a typo asked for nothing"
    );

    let out = run(&[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let done: serde_json::Value = serde_json::from_slice(&out.stdout).expect("a JSON result");
    let listed: serde_json::Value =
        serde_json::from_slice(&b.workflow(&["ls", "--json"]).stdout).unwrap();
    let first = listed["runs"][0]["run"].as_str().unwrap().to_string();

    // One session per audited stage: the context node is not one of them, and the stage answered
    // in the wrong shape is named rather than buried.
    assert_eq!(done["asked"], serde_json::json!(3), "{done}");
    let asked: Vec<&str> = done["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stage"].as_str().unwrap())
        .collect();
    assert_eq!(asked, ["s01-router", "s02-ingest"], "{done}");
    assert!(
        done["stages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["session"].as_str().unwrap().starts_with("s-fake-")),
        "every stage says which session answered it: {done}"
    );
    let skipped = done["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{done}");
    assert_eq!(skipped[0]["stage"], serde_json::json!("s03-bad"));
    let why = skipped[0]["why"].as_str().unwrap();
    assert!(
        why.contains("answered the wrong shape") && why.contains("the answer.suspects[0].severity"),
        "the folder's own schema refused it, `$schema` and `title` read as documentation: {why}"
    );

    // The clusters, gathered from the answers: `fix-router` gets the two suspects s01 reported;
    // the cluster naming no stage and the one whose stage never answered are said, not run.
    let clusters = done["clusters"].as_array().unwrap();
    assert_eq!(clusters.len(), 1, "{done}");
    assert_eq!(clusters[0]["cluster"], serde_json::json!("fix-router"));
    assert_eq!(clusters[0]["suspects"], serde_json::json!(2), "{done}");
    assert!(
        clusters[0]["session"]
            .as_str()
            .unwrap()
            .starts_with("s-fake-"),
        "{done}"
    );
    assert_eq!(
        clusters[0]["items"][0]["status"],
        serde_json::json!("fixed"),
        "{done}"
    );
    let fix_skipped = done["fix_skipped"].as_array().unwrap();
    let reason = |name: &str| {
        fix_skipped
            .iter()
            .find(|s| s["cluster"] == name)
            .and_then(|s| s["why"].as_str())
            .map(String::from)
    };
    assert!(
        reason("fix-bad").unwrap_or_default().contains("no suspect"),
        "{done}"
    );
    assert!(
        reason("fix-merge").unwrap_or_default().contains("no stage"),
        "{done}"
    );
    // What no cluster claims is a person's to place, so it is named with what it reported.
    let unclustered = done["unclustered"].as_array().unwrap();
    assert_eq!(unclustered.len(), 1, "{done}");
    assert_eq!(unclustered[0]["stage"], serde_json::json!("s02-ingest"));
    assert_eq!(unclustered[0]["suspects"], serde_json::json!(1));
    assert_eq!(done["at_once"], serde_json::json!(2));
    assert_eq!(done["model"], serde_json::json!("deepseek"));
    assert_eq!(done["artifact"], serde_json::json!("fake-audit"));

    // `publish.sh` ran once, with the folder and the artifact id, and after every session.
    let now = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = now.lines().collect();
    let published = format!("publish {dir} fake-audit");
    assert_eq!(
        lines.last().copied(),
        Some(published.as_str()),
        "publish is the last step: {now}"
    );
    assert_eq!(now.matches("publish ").count(), 1, "{now}");

    // At most `--max` sessions ran at a time, and two really did run beside each other.
    let (mut live, mut peak) = (0usize, 0usize);
    for line in &lines {
        live += usize::from(line.starts_with("start"));
        live -= usize::from(line.starts_with("end"));
        peak = peak.max(live);
    }
    assert_eq!(live, 0, "every session ended: {now}");
    assert_eq!(now.matches("start").count(), 4, "3 stages and a fix: {now}");
    assert_eq!(peak, 2, "two at a time, never three: {now}");

    // Taken up again, a finished run answers from its journal and asks for nothing: no session,
    // no read, no publish.
    let id = first.as_str();
    let again = b.workflow(&["resume", id]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert_eq!(text(&again.stdout), text(&out.stdout));
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        now,
        "nothing ran again"
    );

    // And the plain-window view says where the run stands, one line per step.
    let seen = b.workflow(&["watch", id, "--once"]);
    assert!(seen.status.success(), "{}", text(&seen.stderr));
    let view = text(&seen.stdout);
    assert!(view.contains("pipeline-audit"), "{view}");
    assert!(view.contains("s01-router"), "one line per stage: {view}");
    assert!(view.contains("fix-router"), "one line per cluster: {view}");
    assert!(view.contains("deepseek"), "which door answered: {view}");
    assert!(view.contains("failed"), "the refused stage is said: {view}");
    let raw = b.workflow(&["watch", id, "--once", "--json"]);
    let raw: serde_json::Value = serde_json::from_slice(&raw.stdout).unwrap();
    assert_eq!(raw["state"], serde_json::json!("done"), "{raw}");
    assert!(
        raw["nodes"][0]["started_ms"].is_number(),
        "a node carries the time its own attempt began: {raw}"
    );
}

/// pipeline-audit's folder in this checkout.
fn audit_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/workflows/pipeline-audit")
}

/// The shipped audit workflow, built once per test binary for the module's target. Nothing else
/// in the workspace compiles a guest (`plugins` is excluded from it), so this is where the source
/// is known to compile at all.
fn audit_module() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pipeline-audit");
        let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .current_dir(audit_src())
            .args([
                "build",
                "--offline",
                "--locked",
                "--release",
                "--target",
                "wasm32-unknown-unknown",
            ])
            .arg("--target-dir")
            .arg(&target)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "{} did not build: {}",
            audit_src().display(),
            String::from_utf8_lossy(&out.stderr)
        );
        target.join("wasm32-unknown-unknown/release/pipeline_audit.wasm")
    })
}

/// branch-triage's folder in this checkout.
fn triage_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/workflows/branch-triage")
}

/// The shipped reviewer, built once per test binary for the module's target. Like every package
/// under `plugins/` it carries its own lock, so the build is `--locked` and resolves from this
/// box's registry cache with nothing written into the checkout.
fn triage_module() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("branch-triage");
        let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .current_dir(triage_src())
            .args([
                "build",
                "--offline",
                "--locked",
                "--release",
                "--target",
                "wasm32-unknown-unknown",
            ])
            .arg("--target-dir")
            .arg(&target)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "{} did not build: {}",
            triage_src().display(),
            String::from_utf8_lossy(&out.stderr)
        );
        target.join("wasm32-unknown-unknown/release/branch_triage.wasm")
    })
}
