//! A Claude Code seat's job on its board: the wait chip names the job and is the link, the pane it
//! opens tails THAT seat's job rather than this session's, `/job j23` opens the same pane, and the
//! seat's job is not this session's to kill.

use super::*;
use letibot_sessionlog::event::{SeatBoard, SeatJobEntry, TodoBy, TodoEntry, TodoNeed, TodoStatus};

/// The seat's own key: the id its board and its jobs are filed under.
const SEAT: &str = "lab2x1/cc-840cabc0-fdad-406e-9959-0ee09d541fb5";

fn job(handle: &str, name: &str, state: &str) -> SeatJobEntry {
    SeatJobEntry {
        handle: handle.into(),
        name: name.into(),
        command: "env SSH_AUTH_SOCK=*** ssh -A lab1x2 nice -n 10 ~/pull-from-lu3.sh".into(),
        state: state.into(),
        running: state == "running",
        started_ms: 1_700_000_000_000,
        elapsed_ms: 183_000,
        produced: 12,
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

/// A head attached to a session with one Claude Code seat's board drawn in the todos pane: a row
/// waiting on a seat job, and the job itself in the board's table.
fn board() -> App {
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: vec![SeatBoard {
            seat: SEAT.into(),
            todos: vec![row(
                "collect the package",
                vec![TodoNeed::Job {
                    handle: "j23".into(),
                }],
            )],
            jobs: vec![job("j23", "pull-lab1x2-data", "running")],
        }],
        session_id: "s1".into(),
        todos: Vec::new(),
    });
    a.key(Key::CtrlT);
    a
}

fn line_with<'a>(lines: &'a [String], words: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.contains(words))
        .unwrap_or_else(|| panic!("{words:?} is drawn: {lines:#?}"))
}

/// The screen row and column `needle` starts at, on the row that also holds `on_row`.
fn at(frame: &[String], on_row: &str, needle: &str) -> (u16, u16) {
    let y = frame
        .iter()
        .position(|l| l.contains(on_row))
        .unwrap_or_else(|| panic!("{on_row:?} is drawn: {frame:#?}"));
    let l = &frame[y];
    let byte = l
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} on {l:?}"));
    (l[..byte].chars().count() as u16, y as u16)
}

/// The chip names the job - the name the seat gave it - and a click on its words opens that seat's
/// job output, not this session's job list. Esc comes back to the todos.
#[test]
fn a_seat_rows_job_chip_names_the_job_and_opens_its_seat_output() {
    let mut a = board();
    let lines = a.todos_lines(160);
    let drawn = line_with(&lines, "collect the package");
    assert!(
        drawn.ends_with("waits on j23 · pull-lab1x2-data"),
        "the job's name is on the chip beside its handle: {drawn:?}"
    );
    let frame = a.screen(160, 40);
    let (x, y) = at(&frame, "collect the package", "waits on");
    assert_eq!(
        a.key(Key::Click { x, y }),
        Some(Action::ReadSeatJobOutput {
            seat: SEAT.into(),
            handle: "j23".into(),
            offset: 0,
        }),
        "the chip is the link to the seat's own job"
    );
    assert_eq!(a.top_surface(), Some(Surface::JobOut));
    let view = a.job_out.as_ref().expect("the pane");
    assert_eq!(view.seat.as_deref(), Some(SEAT));
    assert_eq!(view.job, "j23");
    assert!(
        view.command.contains("SSH_AUTH_SOCK=***"),
        "the pane's header carries the masked command: {:?}",
        view.command
    );
    // A click on the row beside the chip still only selects nothing: a seat's row is no stop.
    a.key(Key::Esc);
    assert_eq!(a.top_surface(), Some(Surface::Todos));
}

/// A job the board's table does not hold is drawn as the bare handle and opens nothing - the chip
/// on a seat row is a link only when the seat's own table names the job.
#[test]
fn a_seat_job_no_table_holds_is_drawn_but_opens_nothing() {
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: vec![SeatBoard {
            seat: SEAT.into(),
            todos: vec![row(
                "chase a ghost",
                vec![TodoNeed::Job {
                    handle: "j404".into(),
                }],
            )],
            jobs: vec![job("j23", "pull-lab1x2-data", "running")],
        }],
        session_id: "s1".into(),
        todos: Vec::new(),
    });
    a.key(Key::CtrlT);
    let lines = a.todos_lines(160);
    assert!(
        line_with(&lines, "chase a ghost").ends_with("waits on j404"),
        "{lines:#?}"
    );
    let frame = a.screen(160, 40);
    let (x, y) = at(&frame, "chase a ghost", "waits on");
    assert_eq!(a.key(Key::Click { x, y }), None);
    assert_eq!(a.top_surface(), Some(Surface::Todos));
    assert!(a.job_out.is_none());
}

/// `/job j23` from the composer opens the same pane as the chip, and `/job j97` is still this
/// session's job. A bare `/job` goes to the daemon for the listing.
#[test]
fn job_with_a_handle_opens_the_seat_job_or_the_sessions() {
    let mut a = board();
    a.apply(ServerFrame::Jobs {
        seq: 0,
        monitors: Vec::new(),
        session_id: "s1".into(),
        jobs: vec![letibot_sessionlog::protocol::JobEntry {
            id: "j97".into(),
            command: "cargo test".into(),
            slug: "pg-timing".into(),
            child: String::new(),
            how: "asked".into(),
            state: "running".into(),
            running: true,
            never_ran: false,
            redirect: None,
            produced: 0,
            cgroup: String::new(),
            elapsed_ms: 10,
        }],
    });
    assert_eq!(
        a.submit("/job j23".into()),
        Some(Action::ReadSeatJobOutput {
            seat: SEAT.into(),
            handle: "j23".into(),
            offset: 0,
        }),
        "a seat's job by its handle"
    );
    assert_eq!(
        a.submit("/job j97".into()),
        Some(Action::ReadJobOutput {
            job: "j97".into(),
            offset: 0,
        }),
        "this session's own job is unchanged"
    );
    let mut a = board();
    assert!(
        matches!(a.submit("/job".into()), Some(Action::Slash { line }) if line == "job"),
        "a bare /job is the daemon's listing"
    );
}

/// The answer fills the pane: the seat job's window is the pane's lines, its own header, and a
/// running seat job is asked again when the follow interval passes - an ended one is not.
#[test]
fn a_seat_job_output_event_fills_the_pane_and_a_running_one_follows() {
    let mut a = board();
    a.now_ms = 2_000_000;
    let frame = a.screen(160, 40);
    let (x, y) = at(&frame, "collect the package", "waits on");
    a.key(Key::Click { x, y });
    assert_eq!(a.top_surface(), Some(Surface::JobOut));
    let _ = a.take_actions();

    a.apply(ServerFrame::Event(env(
        3,
        SessionEvent::SeatJobOutput {
            seat: SEAT.into(),
            job: "j23".into(),
            name: "pull-lab1x2-data".into(),
            command: "env SSH_AUTH_SOCK=*** ssh -A lab1x2".into(),
            from: 0,
            to: 23,
            produced: 23,
            dropped: 0,
            state: "running".into(),
            running: true,
            lines: vec!["pulling 12 files".into(), "done".into()],
            next: None,
        },
    )));
    let drawn = a.screen(160, 40).join("\n");
    assert!(drawn.contains("pulling 12 files"), "{drawn}");
    assert!(drawn.contains("j23"), "{drawn}");

    // A running job's open window asks again once the follow interval has passed, and not before.
    let _ = a.take_actions();
    a.clock(a.now_ms + JOB_OUT_FOLLOW_MS + 1);
    let asked = a.take_actions();
    assert!(
        asked.contains(&Action::ReadSeatJobOutput {
            seat: SEAT.into(),
            handle: "j23".into(),
            offset: 0,
        }),
        "a running seat job is followed like a running session job: {asked:?}"
    );

    // Its ending stops the follow.
    a.apply(ServerFrame::Event(env(
        4,
        SessionEvent::SeatJobOutput {
            seat: SEAT.into(),
            job: "j23".into(),
            name: "pull-lab1x2-data".into(),
            command: "env SSH_AUTH_SOCK=*** ssh -A lab1x2".into(),
            from: 0,
            to: 23,
            produced: 23,
            dropped: 0,
            state: "exited 0".into(),
            running: false,
            lines: vec!["pulling 12 files".into(), "done".into()],
            next: None,
        },
    )));
    a.clock(a.now_ms + JOB_OUT_FOLLOW_MS + 1);
    assert!(
        !a.take_actions()
            .iter()
            .any(|x| matches!(x, Action::ReadSeatJobOutput { .. })),
        "an ended seat job is not polled"
    );
}

/// A seat's job is not this session's to kill: `del` on its pane refuses and says why rather than
/// posting a `/job kill` for a handle this session may not own.
#[test]
fn a_seat_jobs_pane_refuses_the_kill() {
    let mut a = board();
    let frame = a.screen(160, 40);
    let (x, y) = at(&frame, "collect the package", "waits on");
    a.key(Key::Click { x, y });
    let _ = a.take_actions();
    assert_eq!(a.key(Key::Delete), None, "nothing is posted");
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("seat's job") || n.contains("not this session's")),
        "{:?}",
        a.notice
    );
    assert!(
        !a.take_actions()
            .iter()
            .any(|x| matches!(x, Action::Slash { .. })),
        "no kill line was sent"
    );
    // And the bar does not offer what it refuses: no `del kills it` on a seat's job, where the
    // key is a refusal. The line the bar does end on is the one Esc obeys.
    let bar = a.surface_hint(Surface::JobOut);
    assert!(!bar.contains("kills it"), "{bar}");
    assert!(bar.contains("esc back to the todos"), "{bar}");
    // One hint line, not two: rano's own row on the pane (`… Esc to jobs`) is dropped, so nothing
    // on the glass says Esc goes to the jobs list.
    let drawn = a.screen(160, 40).join("\n");
    assert!(!drawn.contains("Esc to jobs"), "{drawn}");
}

/// This session's own job still offers the kill on its pane: the refusal is the seat's job alone.
#[test]
fn a_sessions_own_job_pane_still_says_del_kills_it() {
    let mut a = board();
    a.apply(ServerFrame::Jobs {
        seq: 0,
        monitors: Vec::new(),
        session_id: "s1".into(),
        jobs: vec![letibot_sessionlog::protocol::JobEntry {
            id: "j97".into(),
            command: "cargo test".into(),
            slug: "pg-timing".into(),
            child: String::new(),
            how: "asked".into(),
            state: "running".into(),
            running: true,
            never_ran: false,
            redirect: None,
            produced: 0,
            cgroup: String::new(),
            elapsed_ms: 10,
        }],
    });
    a.key(Key::CtrlQ);
    let drawn = a.screen(160, 40).join("\n");
    assert!(drawn.contains("j97"), "{drawn}");
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::ReadJobOutput {
            job: "j97".into(),
            offset: 0
        }),
        "the jobs pane's enter opens this session's job"
    );
    let bar = a.surface_hint(Surface::JobOut);
    assert!(bar.contains("kills it"), "this session's job: {bar}");
}
