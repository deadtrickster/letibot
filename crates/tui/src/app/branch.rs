//! The `/branch` pane: this session's worktree, its branch against its base, as rows a person can
//! write notes on - and the one message the notes go back to the session as (`docs/diff-notes.md`
//! §6). The diff is `letibot_wire::branch`'s, the reader head-api answers with too, and the message
//! is `letibot_wire::diffnotes`', the writer its route sends through: so a terminal and a chat
//! hand the model the same bytes. Both run git, so both are read on a thread from the loop, the way
//! the git field is ([`App::refresh_branch`]), never from a paint or a keypress.

use std::ops::ControlFlow;
use std::path::Path;
use std::sync::mpsc::TryRecvError;

use letibot_wire::contract::BranchDiff;
use letibot_wire::diffnotes::{self, Note, Side};

use super::*;

/// What reads a worktree's branch against its base: a function of the path, on a thread of its own
/// because it runs git. `Err` is the sentence why there is no diff.
pub(crate) type BranchReader =
    std::sync::Arc<dyn Fn(&str) -> Result<BranchDiff, String> + Send + Sync>;

/// What a thread hands the loop back for the pane.
pub(crate) enum BranchOut {
    /// The branch, or the sentence why it could not be read.
    Read(Result<BranchDiff, String>),
    /// The message written and the notes it carries, or why none was.
    Sent(Result<(String, Vec<Note>), diffnotes::NoteError>),
}

/// One stop of the pane: a file's row, a line of its diff, or a note written on a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BranchStop {
    File(usize),
    /// A line of the file at `file`'s index in the diff, on that side at that number.
    Line {
        file: usize,
        side: Side,
        line: u64,
    },
    /// The note at its index in [`BranchPane::notes`].
    Note(usize),
}

/// The pane's own state. The notes outlive the pane: they are the operator's unsent work, and
/// they go when they are sent.
pub(crate) struct BranchPane {
    /// The diff as last read, or the sentence why there is none.
    pub(crate) read: Option<Result<BranchDiff, String>>,
    /// The thread at work: one at a time, as the git field reads.
    pub(crate) job: Option<std::sync::mpsc::Receiver<BranchOut>>,
    /// [`letibot_wire::branch::read`] in production; a reader a test can hold down.
    pub(crate) reader: BranchReader,
    /// The pane row each stop was drawn on - what the arrows scroll by and a click reads, recorded
    /// by the drawing and never arithmetic over the list (`App::jobs_stop_rows`' rule).
    pub(crate) stop_rows: Vec<usize>,
    pub(crate) stops: Vec<BranchStop>,
    /// An index into the stops.
    pub(crate) sel: usize,
    pub(crate) notes: Vec<Note>,
    /// The line a note is being typed for: `c` on a line sets it, Enter adds the note, Esc drops it.
    pub(crate) marked: Option<Note>,
}

impl BranchPane {
    pub(crate) fn shipped() -> BranchPane {
        BranchPane {
            read: None,
            job: None,
            reader: std::sync::Arc::new(|worktree| {
                letibot_wire::branch::read(Path::new(worktree)).map_err(|why| why.to_string())
            }),
            stop_rows: Vec::new(),
            stops: Vec::new(),
            sel: 0,
            notes: Vec::new(),
            marked: None,
        }
    }
}

impl App {
    /// Open the pane on a fresh reading: what the branch did since it was last open is the point of
    /// opening it. The notes stay.
    pub(crate) fn branch_open(&mut self) {
        self.branch.read = None;
        self.branch.job = None;
        self.branch.marked = None;
        self.refresh_branch();
    }

    /// Start or collect the pane's reading, from the LOOP: it runs git, so neither a frame nor a
    /// keypress waits on it. A reading is asked for once per opening; `f` asks again.
    pub fn refresh_branch(&mut self) {
        if let Some(rx) = &self.branch.job {
            match rx.try_recv() {
                Ok(out) => {
                    self.branch.job = None;
                    self.branch_arrived(out);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.branch.job = None;
                    self.say("the branch's reader stopped without an answer - f reads again");
                }
            }
        }
        if !self.is_open(Surface::Branch) || self.branch.read.is_some() {
            return;
        }
        let ws = self.wiring.workspace.clone();
        if ws.is_empty() {
            self.branch.read = Some(Err("this head does not know the session's folder".into()));
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = self.branch.reader.clone();
        let spawned = std::thread::Builder::new()
            .name("branch".into())
            .spawn(move || {
                let _ = tx.send(BranchOut::Read(reader(&ws)));
            });
        match spawned {
            Ok(_) => self.branch.job = Some(rx),
            Err(_) => {
                self.branch.read = Some(Err("no thread to read the branch on".into()));
            }
        }
    }

    /// What a thread answered: the branch lands, or the batch leaves.
    fn branch_arrived(&mut self, out: BranchOut) {
        match out {
            BranchOut::Read(read) => {
                self.branch.sel = 0;
                self.branch.read = Some(read);
            }
            BranchOut::Sent(Ok((text, sent))) => {
                self.branch.notes.retain(|n| !sent.contains(n));
                self.branch.marked = None;
                // The pane's work is done, and the conversation is where the answer arrives.
                self.close_surface(Surface::Branch);
                self.say(&format!("{} note(s) handed to the session", sent.len()));
                if let Some(action) = self.prompt_line(text) {
                    self.queued.push(action);
                }
            }
            BranchOut::Sent(Err(why)) => self.say(&why.sentence()),
        }
    }

    /// The diff the pane drew, when it drew one.
    pub(crate) fn branch_diff(&self) -> Option<&BranchDiff> {
        self.branch
            .read
            .as_ref()
            .and_then(|read| read.as_ref().ok())
    }

    /// The stops the pane's rows are made of: a file's row, each line of its diff, and each note
    /// under its line. Built from the state, not from the last paint, so a key pressed before the
    /// first frame walks the same list the frame will draw.
    pub(crate) fn branch_stops(&self) -> Vec<BranchStop> {
        let Some(Ok(diff)) = self.branch.read.as_ref() else {
            return Vec::new();
        };
        let mut stops = Vec::new();
        for (fi, f) in diff.files.iter().enumerate() {
            stops.push(BranchStop::File(fi));
            if f.binary || (f.truncated && f.hunks.is_empty()) {
                continue;
            }
            for h in &f.hunks {
                for l in &h.lines {
                    let side = if l.op == "del" { Side::Old } else { Side::New };
                    let line = l.old.or(l.new).unwrap_or(0);
                    stops.push(BranchStop::Line {
                        file: fi,
                        side,
                        line,
                    });
                    for (ni, n) in self.branch.notes.iter().enumerate() {
                        if n.file == f.path && n.side == side && n.line == line {
                            stops.push(BranchStop::Note(ni));
                        }
                    }
                }
            }
        }
        stops
    }

    /// The stop under the cursor, clamped: the table can move under the cursor.
    pub(crate) fn branch_stop(&self) -> Option<BranchStop> {
        let stops = self.branch_stops();
        let n = stops.len();
        stops.get(self.branch.sel.min(n.saturating_sub(1))).copied()
    }

    /// The pane row the stop at the cursor was drawn on, read off the record the pane wrote.
    pub(crate) fn branch_row_of(&self) -> usize {
        let n = self.branch.stops.len();
        self.branch
            .stop_rows
            .get(self.branch.sel.min(n.saturating_sub(1)))
            .copied()
            .unwrap_or(0)
    }

    /// `c`: mark the line under the cursor for a note. A file's row has no line to note, and says so.
    pub(crate) fn branch_mark(&mut self) -> ControlFlow<Option<Action>> {
        let Some(BranchStop::Line { file, side, line }) = self.branch_stop() else {
            if self.branch_diff().is_some() {
                self.say("the cursor is on a file's row - move it to a line to note that line");
            }
            return ControlFlow::Break(None);
        };
        let Some(path) = self
            .branch_diff()
            .and_then(|diff| diff.files.get(file))
            .map(|f| f.path.clone())
        else {
            return ControlFlow::Break(None);
        };
        self.say(&format!(
            "note for {path}:{line} - type it, enter adds it to the batch, esc drops it"
        ));
        self.branch.marked = Some(Note {
            file: path,
            line,
            side,
            text: String::new(),
        });
        ControlFlow::Break(None)
    }

    /// A line submitted while the pane is in front: the note for the marked line. With no line
    /// marked the words are held and `c` is named - they are not spent as a prompt.
    pub(crate) fn branch_note_typed(&mut self, text: &str) -> Option<Action> {
        let Some(mut note) = self.branch.marked.take() else {
            self.set_composer(text);
            self.say(
                "no line is marked - c on a line marks it, then type the note and press enter",
            );
            return None;
        };
        note.text = text.trim().to_string();
        if note.text.is_empty() {
            self.say("an empty note is no note - the line is still marked");
            self.branch.marked = Some(note);
            return None;
        }
        self.branch.notes.push(note.clone());
        self.say(&format!(
            "noted {}:{} - {} to hand over",
            note.file,
            note.line,
            self.branch.notes.len()
        ));
        None
    }

    /// `s`: the batch as ONE prompt. The message is written on a thread - it reads the repository
    /// to quote each line - and leaves through [`App::prompt_line`], the door every typed line
    /// leaves by, when the loop collects it.
    pub(crate) fn branch_send(&mut self) -> ControlFlow<Option<Action>> {
        if self.branch.job.is_some() {
            self.say("the branch is being read - a moment");
            return ControlFlow::Break(None);
        }
        if self.branch.notes.is_empty() {
            self.say(
                "no notes to hand over yet - c on a line marks it, the note you type and enter \
                 add it",
            );
            return ControlFlow::Break(None);
        }
        let Some(Ok(diff)) = self.branch.read.clone() else {
            self.say(
                "the branch has not been read - nothing to send the notes against; f reads it",
            );
            return ControlFlow::Break(None);
        };
        let ws = self.wiring.workspace.clone();
        let notes = self.branch.notes.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("branch-notes".into())
            .spawn(move || {
                let sent =
                    diffnotes::message(Path::new(&ws), &diff, &notes).map(|text| (text, notes));
                let _ = tx.send(BranchOut::Sent(sent));
            });
        match spawned {
            Ok(_) => self.branch.job = Some(rx),
            Err(_) => self.say("no thread to write the notes on - nothing was sent"),
        }
        ControlFlow::Break(None)
    }

    /// `del` on a note's row: that note leaves the batch. Anywhere else the key is nobody's.
    pub(crate) fn branch_drop_note(&mut self) -> ControlFlow<Option<Action>> {
        if let Some(BranchStop::Note(i)) = self.branch_stop()
            && let Some(note) = self.branch.notes.get(i).cloned()
        {
            self.branch.notes.remove(i);
            self.say(&format!("dropped the note on {}:{}", note.file, note.line));
        }
        ControlFlow::Break(None)
    }

    /// `f`: read the branch again - a commit made since the pane opened. The notes stay, anchored
    /// as they are to file and line.
    pub(crate) fn branch_read_again(&mut self) -> ControlFlow<Option<Action>> {
        self.branch_open();
        self.say("reading the branch again…");
        ControlFlow::Break(None)
    }
}
