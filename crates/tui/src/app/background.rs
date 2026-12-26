//! The background runs' half of the head: which the reader opened, what the history cache was drawn
//! with, and the doors - a click on a run's line, `alt-u` on the newest one.
//!
//! Display only (`ui::transcript::background` finds the runs): the store, the transcript rows and
//! what the model was sent are untouched, and a fold hides rows and draws nothing twice.

use super::*;
use crate::ui::transcript::background::Drawn;

impl App {
    /// Does this rung draw every notice row as it is: `loud`, where nothing the head did is folded
    /// away. Below it a run of two notices or more is one line until the reader opens it.
    pub(crate) fn background_unfolded(&self) -> bool {
        self.visibility.shows(Show::System)
    }

    /// Is the run whose first row is `id` open, its rows drawn under its line.
    pub(crate) fn background_is_open(&self, id: &str) -> bool {
        self.background_open.contains(id)
    }

    /// Does this row's span open with a run's line: 1 at a run's first row while the rung folds,
    /// 0 for every other row. The click tables read it, so a line that stands for a run is not
    /// also read as the notice it replaced.
    pub(crate) fn background_header(&self, row: usize) -> usize {
        usize::from(
            !self.background_unfolded()
                && self.background.at(row).is_some_and(|run| run.start == row),
        )
    }

    /// The runs as this frame draws them - none at the rung that folds nothing.
    pub(crate) fn background_drawn(&self) -> Vec<Drawn> {
        if self.background_unfolded() {
            return Vec::new();
        }
        self.background
            .runs()
            .iter()
            .map(|run| run.drawn(self.background_is_open(&self.items[run.start].item_id)))
            .collect()
    }

    /// The cache was drawn with runs this frame draws otherwise - a notice joined the run at the
    /// foot, a body landed inside one - so the history is rewound to the first row where they part
    /// and the walk draws that run again. Rows the cache has not walked yet are the walk's own.
    pub(crate) fn rewind_background(&mut self, drawn: &[Drawn]) {
        let held = |d: &Drawn| d.start < self.hist_upto;
        let old: Vec<&Drawn> = self.background_drawn.iter().filter(|d| held(d)).collect();
        let new: Vec<&Drawn> = drawn.iter().filter(|d| held(d)).collect();
        let both = old.len().min(new.len());
        let parted = (0..both)
            .find(|&i| old[i] != new[i])
            .map(|i| old[i].start.min(new[i].start))
            .or_else(|| old.get(both).or(new.get(both)).map(|d| d.start));
        if let Some(row) = parted {
            self.invalidate_history_from(row);
        }
        self.background_drawn = drawn.to_vec();
    }

    /// Open or fold the run in place, by its first row's id: the one writer a click on its line and
    /// `alt-u` share. `false` when no run opens there, so a caller can go on to what else the row is.
    pub(crate) fn toggle_background(&mut self, id: &str) -> bool {
        let Some(start) = self
            .background
            .runs()
            .iter()
            .find(|run| self.items[run.start].item_id == id)
            .map(|run| run.start)
        else {
            return false;
        };
        if !self.background_open.insert(id.to_string()) {
            self.background_open.remove(id);
        }
        self.invalidate_history_from(start);
        true
    }

    /// `alt-u`: the newest background run, opened or folded again - the keyboard's click on its line.
    pub(crate) fn toggle_newest_background(&mut self) {
        let newest = self
            .background
            .runs()
            .last()
            .map(|run| self.items[run.start].item_id.clone());
        match newest {
            Some(id) => {
                self.toggle_background(&id);
            }
            None => self.say("nothing to open: no run of background updates on the conversation"),
        }
    }

    /// The run a click at window row `y` would open or fold, by its first row's id - read off the
    /// last frame's rows ([`App::background_rows`]), as every click table is.
    pub(crate) fn background_at(&self, y: u16) -> Option<String> {
        self.background_rows
            .iter()
            .find(|(row, _)| *row == usize::from(y))
            .map(|(_, id)| id.clone())
    }

    /// The run lines among window rows `start..end`, as `(row of the window, the run's first row
    /// id)`: the first line of each run's first row's span, read off the spans the walk recorded.
    pub(crate) fn background_rows_in(&self, start: usize, end: usize) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        if self.background_unfolded() {
            return out;
        }
        for sp in &self.spans {
            if sp.at < start || sp.at >= end {
                continue;
            }
            if self
                .background
                .at(sp.row)
                .is_some_and(|run| run.start == sp.row)
            {
                out.push((sp.at - start, self.items[sp.row].item_id.clone()));
            }
        }
        out
    }
}
