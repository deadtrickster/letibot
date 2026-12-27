//! A run as todo rows, on one seat board per box: a row for the run and a row per step, with the
//! waits the board already has. The words of an open row never change, because another board's
//! `todo` wait names a row by them; what became of it is added when it closes.

use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;

use letibot_tokencore::store::{Store, TODO_DETAIL_SEP, TodoBy, TodoItem, TodoNeed, TodoStatus};

use crate::driver::words;
use crate::journal::Ended;
use crate::run::State;
use crate::{Proc, root_in};

/// The board seat's local half: `<box>/workflows`.
pub const SEAT: &str = "workflows";
/// Finished runs kept on the board. A run with an open row is never dropped.
pub const FINISHED_KEPT: usize = 10;
/// The longest account of an outcome a row carries.
const DETAIL_MAX: usize = 300;
/// Between a run's id and a step's key.
const STEP_SEP: &str = " / ";

pub trait Board {
    fn draw(&self, state: &State, processes: &HashMap<String, Proc>) -> Result<(), String>;
}

/// The seat board in the box's store, read by the TUI and head-api.
pub struct StoreBoard {
    data: PathBuf,
    seat: String,
}

impl StoreBoard {
    pub fn new(data: PathBuf, here: &str) -> StoreBoard {
        StoreBoard {
            data,
            seat: format!("{here}/{SEAT}"),
        }
    }
}

impl Board for StoreBoard {
    /// Read, replace this run's rows, write: under a lock, because every run on the box writes the
    /// one board and a board is replaced whole.
    fn draw(&self, state: &State, processes: &HashMap<String, Proc>) -> Result<(), String> {
        let path = root_in(&self.data).join("board.lock");
        let lock = File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        lock.lock()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let store =
            Store::open_set_existing(&self.data, "000000000000").map_err(|e| e.to_string())?;
        let had = store.seat_todos(&self.seat).map_err(|e| e.to_string())?;
        let next = merge(had, &state.started.run, rows(state, processes));
        store
            .put_seat_todos(&self.seat, &next)
            .map_err(|e| e.to_string())
    }
}

/// The run's own rows: the run, then its steps in the order they were asked for.
pub fn rows(state: &State, processes: &HashMap<String, Proc>) -> Vec<TodoItem> {
    let _ = (state, processes);
    vec![]
}

/// `mine` in place of the run's rows in `had`, at the top, and the oldest finished runs dropped.
pub fn merge(had: Vec<TodoItem>, run: &str, mine: Vec<TodoItem>) -> Vec<TodoItem> {
    let _ = (run, mine);
    had
}

/// The run a row belongs to. A run's id holds neither separator.
fn run_of(content: &str) -> &str {
    let end = content
        .find(STEP_SEP)
        .into_iter()
        .chain(content.find(':'))
        .min()
        .unwrap_or(content.len());
    &content[..end]
}

fn pid(p: Proc) -> TodoNeed {
    TodoNeed::Pid {
        pid: p.pid,
        start: p.start,
    }
}

fn with_detail(title: &str, detail: &str) -> String {
    format!("{title}{TODO_DETAIL_SEP}{}", cut(detail))
}

/// One line, bounded.
fn cut(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= DETAIL_MAX {
        return line;
    }
    let head: String = line.chars().take(DETAIL_MAX).collect();
    format!("{head}...")
}
