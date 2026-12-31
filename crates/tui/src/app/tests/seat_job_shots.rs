//! The frames of a Claude Code seat's job on the head: the chip on the seat's row naming the job,
//! and the output pane that chip opens, at 120 and 80 columns.
//! `TUI_SEAT_JOB_SHOTS=<dir>` writes each as `.html` sized to the terminal it was drawn for, which
//! `scripts/tui-reflow-png.sh` turns into a PNG. Nothing is asserted here beyond the frames being
//! the ones meant.

use super::*;
use letibot_sessionlog::event::{SeatBoard, SeatJobEntry, TodoBy, TodoEntry, TodoNeed, TodoStatus};

/// The seat's own key: the id its board and its jobs are filed under.
const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";

fn shot(dir: &std::path::Path, name: &str, a: &mut App, w: usize, h: usize) {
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

fn job(handle: &str, name: &str, produced: u64) -> SeatJobEntry {
    SeatJobEntry {
        handle: handle.into(),
        name: name.into(),
        command: "env SSH_AUTH_SOCK=*** ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh".into(),
        state: "running".into(),
        running: true,
        started_ms: 1_700_000_000_000,
        elapsed_ms: 183_000,
        produced,
    }
}

fn row(content: &str, needs: Vec<TodoNeed>) -> TodoEntry {
    TodoEntry {
        content: content.into(),
        status: TodoStatus::Pending,
        by: TodoBy::Model,
        when: None,
        needs,
        priority: None,
        raised_by: None,
    }
}

/// The todos pane with one seat board: two rows waiting on the seat's jobs, and (when `jobs` is
/// true) the seat's own job table. With no table it is the frame BEFORE: the handles are bare words
/// and nothing on them is a door.
fn board(with_jobs: bool) -> App {
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: vec![SeatBoard {
            seat: SEAT.into(),
            todos: vec![
                row(
                    "collect the package",
                    vec![TodoNeed::Job {
                        handle: "j23".into(),
                    }],
                ),
                row(
                    "check the mirror is in step",
                    vec![TodoNeed::Job {
                        handle: "j24".into(),
                    }],
                ),
            ],
            jobs: match with_jobs {
                true => vec![
                    job("j23", "pull-lab1x2-data", 12),
                    job("j24", "rsync-mirror", 0),
                ],
                false => Vec::new(),
            },
        }],
        session_id: "s1".into(),
        todos: Vec::new(),
    });
    a.key(Key::CtrlT);
    a
}

/// The seat's job output, in the pane the chip opens, as the daemon's answer fills it.
fn with_output(mut a: App) -> App {
    a.now_ms = 2_000_000;
    let frame = a.screen(160, 40);
    let y = frame
        .iter()
        .position(|l| l.contains("collect the package"))
        .expect("the seat's row");
    let byte = frame[y].find("waits on").expect("the chip");
    let x = frame[y][..byte].chars().count() as u16;
    let _ = a.key(Key::Click { x, y: y as u16 });
    a.apply(ServerFrame::Event(env(
        9,
        SessionEvent::SeatJobOutput {
            seat: SEAT.into(),
            job: "j23".into(),
            name: "pull-lab1x2-data".into(),
            command: "env SSH_AUTH_SOCK=*** ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh".into(),
            from: 0,
            to: 148,
            produced: 148,
            dropped: 0,
            state: "running".into(),
            running: true,
            lines: vec![
                "Pulling from lab1x2:/home/dead/packages".into(),
                "  12 files changed, 0 deletions(-)".into(),
                "  copying 12 files to ~/packages".into(),
                "".into(),
            ],
            next: None,
        },
    )));
    a
}

#[test]
fn write_the_seat_job_frames() {
    let Some(dir) = std::env::var_os("TUI_SEAT_JOB_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    // The driver's own runtime dir: nothing this head draws may resolve the box's live one
    // (`/run/user/<uid>/letibot`), where real seats keep their job logs.
    let scratch = letibot_testenv::TempDir::new("seat-job-shots");
    let run = scratch.path().join("run");
    std::fs::create_dir_all(&run).expect("the driver's own runtime dir");
    let _env = letibot_testenv::EnvGuard::lock().set("XDG_RUNTIME_DIR", &run);
    std::fs::create_dir_all(&dir).unwrap();
    let mut before = board(false);
    shot(&dir, "chip-before", &mut before, 120, 40);
    shot(&dir, "chip-before", &mut before, 80, 24);
    let mut after = board(true);
    shot(&dir, "chip-after", &mut after, 120, 40);
    shot(&dir, "chip-after", &mut after, 80, 24);
    let mut pane = with_output(board(true));
    shot(&dir, "output-pane", &mut pane, 120, 40);
    shot(&dir, "output-pane", &mut pane, 80, 24);
}
