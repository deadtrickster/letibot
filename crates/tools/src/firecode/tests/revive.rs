//! A VM that stops under a live session comes back on the session's next call.

use super::*;

/// A firecode whose Nth `up` is run `rN`. `in` runs the command on the host in the project, and
/// refuses in the real one's words once the run has a copy-out record.
const NUMBERED: &str = r#"up) n=$(cat "$ROOT/n" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$ROOT/n"
  mkdir -p "$ROOT/runs/r$n"; echo "$3" > "$ROOT/runs/r$n/project"; exit 0 ;;
info) echo "{\"run\":\"r$(cat "$ROOT/n")\"}" ;;
layer) exit 0 ;;
in) if [ -e "$ROOT/runs/r$(cat "$ROOT/n")/copy_out" ]; then
    echo "[firecode] no VM is running - start one with: firecode up" >&2; exit 1; fi
  cd "$5" && exec sh -c "$6" ;;
down) echo none > "$ROOT/runs/r$(cat "$ROOT/n")/copy_out" ;;
*) exit 0 ;;"#;

struct Box_ {
    root: PathBuf,
    fc: PathBuf,
    spec: FirecodeSpec,
}

fn a_box(name: &str) -> Box_ {
    let root = tmp(name);
    let src = root.join("src");
    file(&src.join("a.txt"), 10);
    let fc = root.join("fc");
    let bin = stub_firecode(&fc, NUMBERED);
    let mut spec = spec_with(&src, &root.join("cache"), &bin);
    spec.owner = Some(spec.name.clone());
    Box_ { root, fc, spec }
}

impl Box_ {
    fn ups(&self) -> usize {
        std::fs::read_to_string(self.fc.join("n"))
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or(0)
    }

    /// Somebody else's `firecode down`: the run ends with `record`.
    fn stopped(&self, run: &str, record: &str) {
        std::fs::write(self.fc.join("runs").join(run).join("copy_out"), record).unwrap();
    }

    /// A delivered tree: the project as the guest left it, with `b.txt` made and `a.txt` removed.
    fn delivered(&self, run: &str) -> PathBuf {
        let out = self.root.join("cache").join(format!("child-{run}"));
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("b.txt"), b"the guest's work").unwrap();
        self.stopped(run, &format!("done {}\n", out.display()));
        out
    }
}

#[test]
fn a_vm_stopped_under_its_session_comes_back_on_the_tree_it_left() {
    let _alone = DOWN_ALL.lock().unwrap_or_else(|e| e.into_inner());
    let b = a_box("revive");
    let vm = FirecodeBackend::up(&b.spec).expect("the VM is placed");
    let out = b.delivered("r1");

    assert_eq!(
        vm.read("b.txt").expect("the next call"),
        b"the guest's work"
    );
    assert_eq!(b.ups(), 2, "one boot for the session, one for the return");
    assert!(
        matches!(vm.read("a.txt"), Err(BackendError::NotFound(_))),
        "a file the guest removed came back"
    );
    assert_eq!(b.ups(), 2, "a VM that is up is not booted again");
    assert!(out.join("b.txt").is_file(), "the delivered tree is kept");
    drop(vm);
    let _ = std::fs::remove_dir_all(&b.root);
}

/// The model is told once, on the call that found it, and a joiner only of what comes after it.
#[test]
fn a_revival_is_told_once() {
    let _alone = DOWN_ALL.lock().unwrap_or_else(|e| e.into_inner());
    let b = a_box("revive-note");
    let vm = FirecodeBackend::up(&b.spec).expect("the VM is placed");
    assert_eq!(vm.take_note(), None);
    b.stopped("r1", "none\n");
    vm.read("a.txt").expect("the next call");
    let note = vm.take_note().expect("the model is told");
    assert!(note.contains("r1") && note.contains("r2"), "{note}");
    assert_eq!(vm.take_note(), None, "said twice");
    assert_eq!(vm.run_id(), "r2");
    drop(vm);
    let _ = std::fs::remove_dir_all(&b.root);
}

/// Work still in the old run's drives is never booted over: the call names it instead.
#[test]
fn a_vm_whose_work_was_not_delivered_is_not_replaced() {
    let _alone = DOWN_ALL.lock().unwrap_or_else(|e| e.into_inner());
    let b = a_box("revive-undelivered");
    let vm = FirecodeBackend::up(&b.spec).expect("the VM is placed");
    b.stopped("r1", "failed no space left\n");
    let said = vm.read("a.txt").expect_err("nothing to read").to_string();
    assert!(said.contains("firecode extract r1"), "{said}");
    assert_eq!(b.ups(), 1, "a VM was booted over undelivered work");
    drop(vm);
    let _ = std::fs::remove_dir_all(&b.root);
}

/// A session this process closed is over: a late call does not boot its VM.
#[test]
fn a_closed_sessions_vm_stays_down() {
    let _alone = DOWN_ALL.lock().unwrap_or_else(|e| e.into_inner());
    let b = a_box("revive-closed");
    let vm = FirecodeBackend::up(&b.spec).expect("the VM is placed");
    vm.close();
    assert!(vm.read("a.txt").is_err());
    assert_eq!(b.ups(), 1);
    drop(vm);
    let _ = std::fs::remove_dir_all(&b.root);
}

/// A job goes through the confinement and never through `read`, so that door asks too.
#[test]
fn a_job_brings_the_vm_back_before_it_starts() {
    let _alone = DOWN_ALL.lock().unwrap_or_else(|e| e.into_inner());
    let b = a_box("revive-job");
    let vm = FirecodeBackend::up(&b.spec).expect("the VM is placed");
    b.stopped("r1", "none\n");
    let confine = FirecodeConfinement::new(
        b.spec.bin.clone().unwrap(),
        vm.project().to_path_buf(),
        Vec::new(),
    );
    confine
        .wrap(&ConfinePlan {
            cwd: vm.project(),
            env: &[],
        })
        .expect("the job starts");
    assert_eq!(b.ups(), 2);
    drop(vm);
    let _ = std::fs::remove_dir_all(&b.root);
}

/// A daemon that restarted holds no record of the VM: the copy and firecode's run record are what
/// is left, and the session opens on them instead of being refused its own copy.
#[test]
fn a_reopened_session_boots_on_what_its_last_vm_delivered() {
    let _alone = DOWN_ALL.lock().unwrap_or_else(|e| e.into_inner());
    let b = a_box("revive-reopen");
    std::mem::forget(FirecodeBackend::up(&b.spec).expect("the VM is placed"));
    b.delivered("r1");
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|vm| !vm.project.starts_with(&b.root));

    let vm = FirecodeBackend::up(&b.spec).expect("the session opens again");
    assert_eq!(vm.read("b.txt").expect("its work"), b"the guest's work");
    drop(vm);
    let _ = std::fs::remove_dir_all(&b.root);
}
