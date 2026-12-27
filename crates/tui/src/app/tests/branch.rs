//! The `/branch` pane: the branch against its base as rows, a note written on a line, and the
//! batch handed to the session as one message (`docs/diff-notes.md` §6). The pane reads a real
//! repository through the reader head-api answers with, so the rows are git's own hunks.

use letibot_wire::contract::{BranchDiff, BranchFile, DiffLine, Hunk};
use letibot_wire::diffnotes::{Note, Side};

use super::*;

/// A repository for the pane: `main` at A, `origin/main` at B (A's child), `topic` at C cut from
/// B. The branch inserts one line after `l07` of `a.txt` and adds `new.txt`. Local `main` is left
/// at A - the state of the operator's main checkout on lab2x1.
struct Repo(std::path::PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    fn git(&self, args: &[&str]) -> String {
        let out = letibot_tools::testing::git(&self.0)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn branched(tag: &str) -> Repo {
        let dir =
            std::env::temp_dir().join(format!("letibot-tui-branch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let repo = Repo(dir);
        repo.git(&["init", "-q", "--initial-branch=main", "."]);
        let mut a = String::new();
        for i in 1..=20u32 {
            a.push_str(&format!("l{i:02}\n"));
        }
        std::fs::write(repo.0.join("a.txt"), &a).expect("write");
        repo.git(&["add", "a.txt"]);
        repo.git(&["commit", "-q", "-m", "base"]);
        let stale = repo.git(&["rev-parse", "HEAD"]);
        std::fs::write(repo.0.join("keep.txt"), "same\nsecond\n").expect("write");
        repo.git(&["add", "keep.txt"]);
        repo.git(&["commit", "-q", "-m", "main moves"]);
        let published = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["update-ref", "refs/remotes/origin/main", &published]);
        repo.git(&["checkout", "-q", "-b", "topic"]);
        let mut lines: Vec<String> = Vec::new();
        for i in 1..=20u32 {
            lines.push(format!("l{i:02}"));
            if i == 7 {
                lines.push("l07 and a half".to_string());
            }
        }
        std::fs::write(repo.0.join("a.txt"), lines.join("\n") + "\n").expect("write");
        std::fs::write(repo.0.join("new.txt"), "hello\n").expect("write");
        repo.git(&["add", "a.txt", "new.txt"]);
        repo.git(&["commit", "-q", "-m", "topic"]);
        repo.git(&["branch", "-f", "main", &stale]);
        repo
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn base(&self) -> String {
        self.git(&["rev-parse", "origin/main"])
    }
}

/// A head attached to a session whose folder is `worktree`, with nothing else on the stack.
fn attached(worktree: &std::path::Path) -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.wiring.workspace = worktree.display().to_string();
    a
}

/// The loop's step for the pane, until its thread has answered.
fn read_out(a: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while a.branch.job.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the branch's thread never answered"
        );
        a.refresh_branch();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A head on the fixture repository with the pane open and the branch read.
fn pane(tag: &str) -> (App, Repo) {
    let repo = Repo::branched(tag);
    let mut a = attached(&repo.0);
    let _ = a.command("branch");
    assert!(a.is_open(Surface::Branch), "/branch opened the pane");
    read_out(&mut a);
    assert!(a.branch_diff().is_some(), "{:?}", a.branch.read);
    // The attach's own asks are not this pane's: a test that counts the actions the pane
    // sends counts from here.
    let _ = a.take_actions();
    (a, repo)
}

/// The screen as plain text, escapes gone.
fn plain(screen: &[String]) -> String {
    screen
        .iter()
        .map(|l| {
            crate::app::keyhints::cells(l)
                .into_iter()
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The cursor onto the inserted line (the fifth stop) and `c`: the line is marked for a note.
fn mark_added_line(a: &mut App) {
    for _ in 0..4 {
        a.key(Key::Down);
    }
    assert_eq!(
        a.branch_stop(),
        Some(BranchStop::Line {
            file: 0,
            side: Side::New,
            line: 8
        })
    );
    a.key(Key::Char('c'));
    assert_eq!(
        a.branch.marked,
        Some(Note {
            file: "a.txt".into(),
            line: 8,
            side: Side::New,
            text: String::new()
        })
    );
}

/// The pane's rows, pinned: the title with the three facts, a file per stop, the hunks with both
/// gutters, and the foot. This is the picture the design note's §6 draws.
#[test]
fn the_pane_draws_the_branch_against_its_base_and_pins_its_picture() {
    let (mut a, repo) = pane("picture");
    let rows = a.branch_lines(100);
    let want = vec![
        format!(
            "branch — topic against origin/main (merge base {}) · 1 commit · +2 −0 in 2 files",
            &repo.base()[..8]
        ),
        String::new(),
        "▸ a.txt · modified · +1 −0".to_string(),
        "    @@ -5,6 +5,7 @@".to_string(),
        "   5  5   l05".to_string(),
        "   6  6   l06".to_string(),
        "   7  7   l07".to_string(),
        "      8 + l07 and a half".to_string(),
        "   8  9   l08".to_string(),
        "   9 10   l09".to_string(),
        "  10 11   l10".to_string(),
        "  new.txt · added · +1 −0".to_string(),
        "    @@ -0,0 +1,1 @@".to_string(),
        "      1 + hello".to_string(),
        String::new(),
        "no notes yet - c on a line marks it, the note you type and enter add it".to_string(),
    ];
    assert_eq!(rows, want);
    assert_eq!(a.branch.stops.len(), 10, "a file and every line is a stop");
    // And it is what the screen draws in the conversation's rectangle, with its keys on the bar.
    let screen = plain(&a.screen(200, 30));
    assert!(screen.contains("▸ a.txt · modified · +1 −0"), "{screen}");
    assert!(screen.contains("+ l07 and a half"), "{screen}");
    assert!(
        screen.contains("c marks the line under the cursor for a note"),
        "{screen}"
    );
    assert!(
        screen.contains("s hands the notes to the session as one message"),
        "{screen}"
    );
}

/// `c` marks the line under the cursor; while a line is marked every letter types, `s` included;
/// Enter adds the note and draws it under its line; `s` hands the batch to the session as ONE
/// prompt through the door every typed line leaves by, and the pane gives way to the conversation.
#[test]
fn a_note_is_written_on_the_marked_line_and_the_batch_leaves_as_one_prompt() {
    let (mut a, repo) = pane("note");
    mark_added_line(&mut a);
    typed(&mut a, "should be None");
    assert_eq!(a.editor.text(), "should be None", "the letters typed");
    assert!(
        a.branch.job.is_none(),
        "`s` was a letter of the note, not the send"
    );
    let sent = a.key(Key::Enter);
    assert!(sent.is_none(), "the note is not a prompt: {sent:?}");
    assert!(
        a.editor.text().is_empty(),
        "the composer emptied into the note"
    );
    assert_eq!(
        a.branch.notes,
        [Note {
            file: "a.txt".into(),
            line: 8,
            side: Side::New,
            text: "should be None".into()
        }]
    );
    // Drawn under its line, and a stop of its own.
    let rows = a.branch_lines(100);
    let at = rows
        .iter()
        .position(|r| r.ends_with("+ l07 and a half"))
        .expect("the line");
    assert_eq!(rows[at + 1], "        ✎ should be None");
    let stop = a
        .branch
        .stop_rows
        .iter()
        .position(|&r| r == at)
        .expect("the line is a stop");
    assert_eq!(a.branch.stop_rows[stop + 1], at + 1);
    assert_eq!(a.branch.stops[stop + 1], BranchStop::Note(0));
    assert!(
        rows.last().unwrap().starts_with("1 note to hand over"),
        "{rows:?}"
    );

    // `s` on an empty composer: the message is written on a thread, and the notes stay until it is.
    let head = repo.head();
    let base = repo.base();
    let _ = a.key(Key::Char('s'));
    assert!(a.branch.job.is_some(), "the message is written on a thread");
    assert_eq!(a.branch.notes.len(), 1);
    read_out(&mut a);
    let actions = a.take_actions();
    let [Action::Prompt(p)] = actions.as_slice() else {
        panic!("one prompt, got {actions:?}")
    };
    assert_eq!(
        p.text,
        format!(
            "Notes on the diff of `topic` against origin/main — 1 note in 1 file, at {} (merge base {}).\n\
             `new` quotes the line at the head; `old` a line the branch removed. Each note stands under the line it is about.\n\
             \n\
             a.txt:8 (new)\n    l07 and a half\n  should be None",
            &head[..8],
            &base[..8]
        )
    );
    assert!(a.branch.notes.is_empty(), "sent, and gone");
    assert!(
        !a.is_open(Surface::Branch),
        "the pane gave way to the conversation"
    );
    assert_eq!(
        a.pending_prompts.as_slice(),
        std::slice::from_ref(&p.text),
        "the echo stays until the transcript takes the words over"
    );
}

/// What the pane cannot do it says, and nothing is sent: `c` on a file's row, `s` with no notes,
/// Enter with a line typed and no line marked. Esc drops the marked line before the pane.
#[test]
fn the_pane_refuses_what_it_cannot_do_and_says_why() {
    let (mut a, _repo) = pane("refuses");
    // The cursor starts on a.txt's row, which has no line to note.
    a.key(Key::Char('c'));
    assert!(a.branch.marked.is_none());
    assert!(
        a.notice
            .as_deref()
            .unwrap_or_default()
            .contains("file's row"),
        "{:?}",
        a.notice
    );
    a.key(Key::Char('s'));
    assert!(a.branch.job.is_none(), "nothing to hand over");
    let sent = a.take_actions();
    assert!(sent.is_empty(), "nothing was sent: {sent:?}");
    assert!(
        a.notice
            .as_deref()
            .unwrap_or_default()
            .contains("no notes to hand over"),
        "{:?}",
        a.notice
    );
    // A line typed with nothing marked is held, not spent.
    typed(&mut a, "not a note");
    let sent = a.key(Key::Enter);
    assert!(sent.is_none(), "{sent:?}");
    assert_eq!(a.editor.text(), "not a note");
    assert!(a.branch.notes.is_empty());
    a.set_composer("");
    // Esc drops the marked line first, and closes the pane the second time.
    mark_added_line(&mut a);
    a.key(Key::Esc);
    assert!(a.branch.marked.is_none());
    assert!(a.is_open(Surface::Branch), "the first Esc dropped the mark");
    a.key(Key::Esc);
    assert!(
        !a.is_open(Surface::Branch),
        "the second Esc closed the pane"
    );
}

/// `del` on a note's row drops that note; the notes written so far outlive the pane, and a
/// reopening finds them under their lines.
#[test]
fn del_drops_the_note_under_the_cursor_and_the_notes_outlive_the_pane() {
    let (mut a, _repo) = pane("del");
    mark_added_line(&mut a);
    typed(&mut a, "keep an eye on this one");
    let _ = a.key(Key::Enter);
    // The cursor is on the line; the note's row is the next stop.
    a.key(Key::Down);
    assert_eq!(a.branch_stop(), Some(BranchStop::Note(0)));
    // `del` anywhere else is nobody's: on the line above it drops nothing.
    a.key(Key::Up);
    a.key(Key::Delete);
    assert_eq!(a.branch.notes.len(), 1);
    a.key(Key::Down);
    a.key(Key::Delete);
    assert!(a.branch.notes.is_empty());
    assert!(!a.branch_lines(100).iter().any(|r| r.contains('✎')));
    // A note written, then the pane closed and opened again: still there.
    a.key(Key::Up);
    a.key(Key::Char('c'));
    typed(&mut a, "why is this here");
    let _ = a.key(Key::Enter);
    a.key(Key::Esc);
    assert!(!a.is_open(Surface::Branch));
    let _ = a.command("branch");
    read_out(&mut a);
    assert!(
        a.branch_lines(100)
            .iter()
            .any(|r| r == "        ✎ why is this here")
    );
}

/// A batch is anchored to the head the diff was read at: once the branch moves, `s` sends nothing
/// and says why, the notes stay, and `f` reads the branch again with the notes still under their
/// lines.
#[test]
fn a_batch_read_at_a_head_that_moved_is_refused_and_f_reads_again() {
    let (mut a, repo) = pane("moved");
    mark_added_line(&mut a);
    typed(&mut a, "should be None");
    let _ = a.key(Key::Enter);
    let before = repo.head();
    std::fs::write(
        repo.0.join("late.txt"),
        "a commit made since the diff was read\n",
    )
    .expect("write");
    repo.git(&["add", "late.txt"]);
    repo.git(&["commit", "-q", "-m", "late"]);
    let _ = a.key(Key::Char('s'));
    read_out(&mut a);
    assert!(a.take_actions().is_empty(), "nothing was sent");
    assert_eq!(a.branch.notes.len(), 1, "the notes stay");
    assert!(a.is_open(Surface::Branch));
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains(&format!("from {} to {}", &before[..8], &repo.head()[..8]))
            && said.contains("Nothing was sent"),
        "{said}"
    );
    // `f`: a fresh reading, the new commit in the title, the note still under its line.
    a.key(Key::Char('f'));
    assert!(a.branch.read.is_none(), "a fresh reading is asked for");
    read_out(&mut a);
    let rows = a.branch_lines(100);
    assert!(rows[0].contains("· 2 commits ·"), "{rows:?}");
    assert!(
        rows.iter().any(|r| r == "        ✎ should be None"),
        "{rows:?}"
    );
}

/// A folder that is no repository is a sentence in the pane, not an empty list.
#[test]
fn a_folder_that_is_no_repository_says_so_in_the_pane() {
    let dir = std::env::temp_dir().join(format!("letibot-tui-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let mut a = attached(&dir);
    let _ = a.command("branch");
    read_out(&mut a);
    assert!(a.branch_diff().is_none());
    let rows = a.branch_lines(100);
    assert_eq!(
        rows[2],
        "    not a git repository, or a repository with no commit yet"
    );
    assert!(rows.last().unwrap().contains("no notes yet"), "{rows:?}");
    std::fs::remove_dir_all(&dir).ok();
}

// ─────────────────────────────── the picture ───────────────────────────────

/// A path long enough to be cut at eighty columns: the pane's file row, a note's `file:line` and
/// the marked line's foot all carry it.
pub(super) const LONG_PATH: &str = "crates/tui/src/app/tests/data/some/very/long/directory/path/that/is/cut/at/eighty/columns/branch_pane_picture.rs";

/// A note long enough to wrap at eighty columns and to stay one row at two hundred.
pub(super) const LONG_NOTE: &str = "this should be `Option<&str>`: the reader answers a borrowed line and nobody owns it, so by value every caller clones the whole file's text for nothing";

/// The pane's picture fixture: a branch with a long path, hunks whose line numbers run to four
/// digits, a file over the budget, two notes - one long - and a third line marked for the note
/// being typed. `tests/reflow.rs` and the two goldens read it, so the picture they check is the
/// picture a person reads.
pub(super) fn picture() -> App {
    let line = |op: &'static str, old: Option<u64>, new: Option<u64>, text: &str| DiffLine {
        op,
        old,
        new,
        text: text.into(),
    };
    let hunk =
        |old_start: u64, old_lines: u64, new_start: u64, new_lines: u64, lines: Vec<DiffLine>| {
            Hunk {
                old_start,
                old_lines,
                new_start,
                new_lines,
                lines,
            }
        };
    let file =
        |path: &str, added: u64, removed: u64, truncated: bool, hunks: Vec<Hunk>| BranchFile {
            path: path.into(),
            status: "modified",
            added,
            removed,
            binary: false,
            truncated,
            hunks,
        };
    let diff = BranchDiff {
        worktree: "/home/dead/Projects/letibot/letibot".into(),
        branch: "pk/75675768/idea-diff-notes-2".into(),
        base: "origin/main".into(),
        base_from: "branch",
        merge_base: "82de940dc0c462c560e1f728cc0576173598d129".into(),
        head: "c40429759889ae71313cd14cafe3483ef1ce6e73".into(),
        commits: 7,
        added: 6_104,
        removed: 3,
        truncated: true,
        files: vec![
            file(
                LONG_PATH,
                2,
                1,
                false,
                vec![hunk(
                    1234,
                    8,
                    1234,
                    9,
                    vec![
                        line(
                            "context",
                            Some(1234),
                            Some(1234),
                            "fn read_with(dir: &Path, limits: &Limits) -> Result<BranchDiff, ReadError> {",
                        ),
                        line(
                            "context",
                            Some(1235),
                            Some(1235),
                            "    let head = head(dir)?;",
                        ),
                        line(
                            "del",
                            Some(1236),
                            None,
                            "    let text = text_of(dir, &path)?;",
                        ),
                        line(
                            "add",
                            None,
                            Some(1236),
                            "    let text = show(dir, rev, path)?;",
                        ),
                        line(
                            "context",
                            Some(1237),
                            Some(1237),
                            "    let mut files = Vec::new();",
                        ),
                        line(
                            "context",
                            Some(1238),
                            Some(1238),
                            "    for (i, c) in counts.iter().enumerate() {",
                        ),
                        line(
                            "add",
                            None,
                            Some(1239),
                            "        // a removed line is the base's, numbered on the base's side",
                        ),
                        line(
                            "context",
                            Some(1239),
                            Some(1240),
                            "        let binary = c.added.is_none() || c.removed.is_none();",
                        ),
                    ],
                )],
            ),
            file(
                "crates/wire/src/diffnotes.rs",
                1,
                0,
                false,
                vec![hunk(
                    46,
                    2,
                    46,
                    3,
                    vec![
                        line(
                            "context",
                            Some(46),
                            Some(46),
                            "pub fn message(dir: &Path, diff: &BranchDiff, notes: &[Note]) -> Result<String, NoteError> {",
                        ),
                        line("add", None, Some(47), "    check(notes)?;"),
                        line(
                            "context",
                            Some(47),
                            Some(48),
                            "    let now = branch::head_of(dir)?;",
                        ),
                    ],
                )],
            ),
            file("docs/diff-notes.md", 6_100, 0, true, Vec::new()),
        ],
    };
    let mut a = app();
    a.session_id = "s".into();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    a.wiring.workspace = "/home/dead/Projects/letibot/letibot".into();
    a.branch.reader = std::sync::Arc::new(move |_| Ok(diff.clone()));
    let _ = a.command("branch");
    read_out(&mut a);
    let _ = a.take_actions();
    a.branch.notes = vec![
        note(
            LONG_PATH,
            1234,
            Side::New,
            "why eight lines of context here?",
        ),
        note(LONG_PATH, 1236, Side::New, LONG_NOTE),
    ];
    // The added comment at new 1239 is the line a third note is being typed for: the cursor is on
    // it, which is also what scrolls the pane to the notes above it.
    a.branch.marked = Some(note(LONG_PATH, 1239, Side::New, ""));
    a.branch.sel = a
        .branch_stops()
        .iter()
        .position(|s| matches!(s, BranchStop::Line { line: 1239, .. }))
        .expect("the marked line is a stop");
    a
}

fn note(file: &str, line: u64, side: Side, text: &str) -> Note {
    Note {
        file: file.into(),
        line,
        side,
        text: text.into(),
    }
}

/// The screen as a person reads it at `w` by `h`: one line per row, the escapes and the trailing
/// blanks gone.
fn shot(a: &mut App, w: usize, h: usize) -> String {
    plain(&a.screen(w, h))
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The pane's picture at the two widths the operator reads it at, pinned (`data/branch-80.txt`,
/// `data/branch-200.txt`): the long path cut with an ellipsis and never sawn, the marked line and
/// its foot, the two notes under their lines, and the long one whole.
#[test]
fn the_pane_looks_like_this_at_eighty_and_at_two_hundred_columns() {
    for (w, h) in [(80, 24), (200, 60)] {
        let mut a = picture();
        let now = shot(&mut a, w, h);
        assert_eq!(golden(&format!("branch-{w}.txt"), now.clone()), now);
        // Not an empty picture: a golden regenerated from a head that drew nothing would pass for
        // ever. The long note wraps whole, so its last words are on the glass at eighty too.
        assert!(
            now.contains("why eight lines of context here?"),
            "{w}x{h}: {now}"
        );
        assert!(
            now.contains("whole file's text for nothing"),
            "{w}x{h}: {now}"
        );
        // A path that does not fit keeps its file name: the head goes, never the name.
        assert!(
            now.contains("branch_pane_picture.rs · modified · +2 −1"),
            "{w}x{h}: {now}"
        );
    }
    let wide = shot(&mut picture(), 200, 60);
    assert!(wide.contains(LONG_PATH), "the path is whole at 200: {wide}");
    assert!(
        wide.contains("branch_pane_picture.rs:1239 - type it, enter adds it"),
        "{wide}"
    );
    assert!(
        wide.contains("pk/75675768/idea-diff-notes-2 against origin/main"),
        "{wide}"
    );
    assert!(wide.contains("2 notes to hand over"), "{wide}");
    // One row at two hundred - and the code marks are gone, as `clean_line` reads them.
    assert!(
        wide.lines().any(|r| r.contains("this should be Option<&str>: the reader answers a borrowed line and nobody owns it, so by value every caller clones the whole file's text for nothing")),
        "the long note is one row at 200: {wide}"
    );
}
