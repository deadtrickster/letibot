//! A seat's job at 80 columns: the chip keeps the job's name before the row's title, the heading
//! keeps its point, and the output pane leads its bar with the way back and names whose job it is.

use super::*;
use letibot_sessionlog::event::{SeatBoard, SeatJobEntry, TodoBy, TodoEntry, TodoNeed, TodoStatus};

const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";

fn job(handle: &str, name: &str) -> SeatJobEntry {
    SeatJobEntry {
        handle: handle.into(),
        name: name.into(),
        command: "ssh -A lab1x2 ~/pull-from-lu3.sh".into(),
        state: "running".into(),
        running: true,
        started_ms: 1_700_000_000_000,
        elapsed_ms: 183_000,
        produced: 0,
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
    a.session_id = "s1".into();
    a.apply(ServerFrame::Todos {
        seats: vec![SeatBoard {
            seat: SEAT.into(),
            todos: vec![
                row("collect the package", "j23"),
                row("check the mirror is in step", "j24"),
            ],
            jobs: vec![job("j23", "pull-lab1x2-data"), job("j24", "rsync-mirror")],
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

#[test]
fn at_80_a_seat_rows_chip_keeps_the_jobs_name_and_the_title_gives_way() {
    let mut a = board();
    let frame = a.screen(80, 24);
    let line = line_with(&frame, "waits on j24");
    assert!(line.contains("waits on j24 · rsync-mirror"), "{line}");
    assert!(line.contains("— model"), "{line}");
    assert!(
        line.contains('…') && !line.contains("check the mirror is in step"),
        "the title is what is cut: {line}"
    );
    let heading = line_with(&frame, "seat board");
    assert!(heading.contains("read only"), "{heading}");
    assert!(!heading.ends_with('…'), "the heading fits: {heading}");
}

#[test]
fn a_seat_jobs_output_leads_with_esc_and_names_the_job_and_the_seat() {
    let mut a = board();
    assert!(a.open_seat_job_out(SEAT, "j23").is_some());
    let bar = a.surface_hint(Surface::JobOut);
    assert!(bar.starts_with("esc back to the todos"), "{bar}");
    assert!(bar.contains("↑↓ pgup/pgdn scroll"), "{bar}");
    let frame = a.screen(80, 24).join("\n");
    assert!(
        frame.contains("job output — j23 · pull-lab1x2-data ·"),
        "{frame}"
    );
    assert!(
        frame.contains("esc back to the todos"),
        "the way back survives 80 columns:\n{frame}"
    );
}
