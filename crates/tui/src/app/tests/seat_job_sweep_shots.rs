//! The seat job frames the UI review asked for: the chip and the output pane at 80x24, 94x48 and
//! 120x36, with a job that wrote 148 bytes, one running with nothing yet, and one ended empty.
//! `TUI_SEAT_JOB_SWEEP_SHOTS=<dir>` writes each as `.html` and `.txt`; nothing is asserted.

use super::*;
use letibot_sessionlog::event::{SeatBoard, SeatJobEntry, TodoBy, TodoEntry, TodoNeed, TodoStatus};

const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
const CMD: &str = "env SSH_AUTH_SOCK=*** ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh";
const SIZES: [(usize, usize); 3] = [(80, 24), (94, 48), (120, 36)];

fn shot(dir: &std::path::Path, name: &str, a: &mut App) {
    for (w, h) in SIZES {
        let rows = a.screen(w, h);
        std::fs::write(
            dir.join(format!("{name}-{w}x{h}.html")),
            super::reflow_shot::page(&rows, w, h),
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{name}-{w}x{h}.txt")),
            super::reflow::plain_of(&rows).join("\n"),
        )
        .unwrap();
    }
}

fn job(handle: &str, name: &str, state: &str, produced: u64) -> SeatJobEntry {
    SeatJobEntry {
        handle: handle.into(),
        name: name.into(),
        command: CMD.into(),
        state: state.into(),
        running: state == "running",
        started_ms: 1_700_000_000_000,
        elapsed_ms: 183_000,
        produced,
    }
}

fn row(content: &str, handle: &str) -> TodoEntry {
    TodoEntry {
        content: content.into(),
        status: TodoStatus::Pending,
        by: TodoBy::Model,
        when: None,
        needs: vec![TodoNeed::Job {
            handle: handle.into(),
        }],
        priority: None,
        raised_by: None,
    }
}

fn board() -> App {
    let mut a = app();
    // The terminal's colours, so the frame shows the ink a reader sees.
    a.cfg.color = true;
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: vec![SeatBoard {
            seat: SEAT.into(),
            todos: vec![
                row("collect the package", "j23"),
                row("check the mirror is in step", "j24"),
                row("pull the nightly logs", "j25"),
            ],
            jobs: vec![
                job("j23", "pull-lab1x2-data", "running", 148),
                job("j24", "rsync-mirror", "running", 0),
                job("j25", "fetch-logs", "exited 0", 0),
            ],
        }],
        session_id: "s1".into(),
        todos: Vec::new(),
    });
    a.key(Key::CtrlT);
    a
}

fn output(handle: &str, name: &str, state: &str, lines: Vec<String>) -> App {
    let mut a = board();
    a.now_ms = 2_000_000;
    let _ = a.open_seat_job_out(SEAT, handle);
    let produced = lines.iter().map(|l| l.len() as u64 + 1).sum();
    a.apply(ServerFrame::Event(env(
        9,
        SessionEvent::SeatJobOutput {
            seat: SEAT.into(),
            job: handle.into(),
            name: name.into(),
            command: CMD.into(),
            from: 0,
            to: produced,
            produced,
            dropped: 0,
            state: state.into(),
            running: state == "running",
            lines,
            next: None,
        },
    )));
    a
}

#[test]
fn write_the_seat_job_sweep_frames() {
    let Some(dir) = std::env::var_os("TUI_SEAT_JOB_SWEEP_SHOTS").map(std::path::PathBuf::from)
    else {
        return;
    };
    let scratch = letibot_testenv::TempDir::new("seat-job-sweep-shots");
    let run = scratch.path().join("run");
    std::fs::create_dir_all(&run).expect("the driver's own runtime dir");
    let _env = letibot_testenv::EnvGuard::lock().set("XDG_RUNTIME_DIR", &run);
    std::fs::create_dir_all(&dir).unwrap();
    shot(&dir, "chip", &mut board());
    let wrote = [
        "Pulling from lab1x2:/home/dead/packages",
        "  12 files changed, 0 deletions(-)",
        "  copying 12 files to ~/packages",
    ];
    shot(
        &dir,
        "output-148",
        &mut output(
            "j23",
            "pull-lab1x2-data",
            "running",
            wrote.iter().map(|l| l.to_string()).collect(),
        ),
    );
    shot(
        &dir,
        "output-running-0",
        &mut output("j24", "rsync-mirror", "running", Vec::new()),
    );
    shot(
        &dir,
        "output-exited-0",
        &mut output("j25", "fetch-logs", "exited 0", Vec::new()),
    );
}
