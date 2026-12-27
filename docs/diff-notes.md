# Notes on diff lines, back to the agent as one message

Package `idea-diff-notes` (the agent-tools report's "Diff line notes back to the agent", from Orca
and Happier). A person reads what a branch did against its base, writes notes on lines, and the
notes reach the session that owns the branch as ONE message: `file:line`, the code line, the note,
grouped by file. The TUI gets a pane to do it in; letichat's UI comes in its own rc and reads the
same two routes.

References are at `82de940dc`.

## 1. What exists (IS)

- **Hunks with line anchors are already a contract type.** A tool fence's `edits` are
  `letibot_wire::contract::{FileDiff, Hunk, DiffLine}` (`crates/wire/src/contract.rs:231-297`): each
  line carries its `op` (`context`, `add`, `del`) and its 1-based number on the side it has
  (`old`, `new`), `null` on the other. `head_api/diffs.rs` cuts them from a call's `edits` excerpt
  with `rano::diff`; the TUI's edit card cuts the same excerpt the same way. That is "our existing
  diff view": a tool call's change to ONE file.
- **A branch's diff against its base exists as text only.** `leticode_diff`
  (`crates/bridge/src/diff.rs`) answers branch, base, merge base, log, stat, and the full diff as
  one string when asked. Its base rule (`diff.rs:9-27`) is: the upstream if the branch has one,
  else `main`, else `master`.
- **The TUI has no package diff view.** The diff popup (`app/diff_popup.rs`) is one tool call's
  file change; `/diff` is the split-or-unified layout setting (`app/commands.rs:751`). No pane
  shows a branch's diff, so there is nowhere to put "a key to add a note on the line under the
  cursor" yet.
- **One message from a head, pinned byte for byte, has a precedent**: `letibot_wire::proposal`
  builds the person's edit lines "so every head sends the model the same bytes; the corpus's
  `proposal` family pins them" (`crates/wire/src/proposal.rs:1-6`).

## 2. Decisions (PROPOSED)

**D1 - one reader, in `letibot-wire`.** `letibot_wire::branch` reads a worktree's diff against its
base and fills `BranchDiff`/`BranchFile` (the existing `Hunk`/`DiffLine` inside). Both heads call
it: head-api's route and the TUI's pane. It lives in `letibot-wire` because that is the one crate
both already hold (`crates/tui/Cargo.toml`, `crates/bridge/Cargo.toml`), its types belong to the
head-api contract the crate defines, and no dependency edge moves. It runs `git` and nothing else.
`leticode_diff`'s own base rule is deleted and reads through the same function (I36: one mechanism
for "which commit is this branch's base").

**D2 - the base is the candidate with the NEWEST merge base.** Candidates, in order: the upstream
when the branch has one (then it alone, as today), else `main`, `master`, `origin/main`,
`origin/master`. Among those that exist, the one whose merge base with `HEAD` is the most advanced
wins (a later candidate wins only when the current merge base is its ancestor); ties keep the
earlier. Reason, measured on this box: the main checkout's local `main` is 539 commits behind
`origin/main` (2026-12-18 against 2026-12-27), so the old rule answers a package's diff with 539
commits of other people's work, which is the "work this branch undid" defect `diff.rs:61-62`
already describes, on the other side. A local `main` that is AHEAD of `origin/main` still wins,
because its merge base is the newer one.

**D3 - the notes' text is the repository's, read by the server.** A note is `{file, line, side,
text}`. `side` is `new` (the line at the branch's head) or `old` (a line the branch removed, as it
was at the merge base); absent means `new`. The message quotes the code line from `git show <rev>:<file>`,
not from what the client typed, so a note cannot quote a line that is not there: a line that does
not exist at that revision is refused with its `file:line`, and nothing is sent.

**D4 - a note is anchored to a head, and a moved head refuses the batch.** `BranchDiff` names
`head`. A batch may carry the `head` it was read at; when that is not `HEAD` any more the route
answers `409 head_moved` and sends nothing. The TUI, which sends the prompt itself, asks the same
function (`diffnotes::message`) and gets the same refusal. Refetch, re-anchor.

**D5 - ONE prompt on the queue lane.** The batch is one user message, sent as a prompt behind a
running turn (`PromptDelivery::Queue`): a review is its own turn, never a steer that splits a run.
The head-api route waits for the daemon's `Accepted`/`Rejected` for that prompt before it answers,
so "sent" means the daemon took it.

**D6 - the TUI pane is new, and small.** `Surface::Branch`, opened by `/branch`, is a list pane in
the shape of `/skills` and `/monitors` (`app/surface.rs`, `app/keys/bindings.rs`): the branch's
files and their hunks as rows, read in the background the way the picker reads the fleet
(`app/sessions_pane.rs:1372-1412`). `c` marks the line under the cursor, the note is typed into
the composer and Enter adds it; `s` sends the batch; `del` drops the note under the cursor; `f`
reads the branch again (§6 has the table and why the letters are these). No new card, no new
`Action`, no protocol frame: the batch leaves through `App::submit`'s prompt path like a line the
person typed.

## 3. The contract (additive)

Two route names join `ROUTE_NAMES` (`crates/wire/src/lib.rs`), the generated TypeScript and the
`info.json` golden: `sessions.diff` and `sessions.diff.notes`. `HEAD_API_PROTOCOL` stays `1`: no
key changed meaning, none was removed. Both routes sit under `/v1/sessions/`, so they are the
owner's alone, like every route there.

| route | answers |
|---|---|
| `GET /v1/sessions/{model}/diff` | `200` a `BranchDiff`; `404 no_session`; `409 not_a_repository`, `409 no_base`, `409 no_merge_base` (each with git's sentence); `500` when git fails |
| `POST /v1/sessions/{model}/diff/notes` with `{"notes":[{file,line,side?,text}],"head"?}` | `200 {"sent":true,"notes":N,"head":<sha>,"note":<the daemon's>,"text":<the message>}`, once the daemon has taken the prompt; `400 no_notes`, `400 too_many_notes`, `400 bad_note` (which note, why); `409 head_moved`; `409 no_line` (`file:line` has no such line on that side); `409 session_stopped` (no daemon answers; wake it and send again); `403 not_owner`; `502` when the daemon refused or did not answer - the batch was then sent once and may be queued |

`BranchDiff` (`Described`, so letichat's types are generated from it):

```
worktree, branch, base, base_from ("upstream" | "branch"), merge_base, head,
commits, added, removed, truncated, files: [BranchFile]
```

`BranchFile`:

```
path, status ("added" | "modified" | "deleted"), added, removed, binary, truncated,
hunks: [Hunk]
```

`added`/`removed` are the whole file's counts (0 and 0 for a binary file), correct even when
`truncated` is set and the hunks were dropped: a card that drops a file silently says the change
was smaller than it was (`head_api/diffs.rs:43-45`).

## 4. The reader

`letibot_wire::branch::read(worktree)` runs, in order:

1. `rev-parse --verify HEAD` and `rev-parse --abbrev-ref HEAD`: the head and the branch's name
   (`HEAD` when detached). No commit yet is `not_a_repository`.
2. The base (D2): the upstream, then which of the four names exist
   (`rev-parse --verify --quiet <name>^{commit}`), then each one's `merge-base HEAD <name>`, then
   the newest by `merge-base --is-ancestor`.
3. `rev-list --count <merge_base>..<head>`: `commits`.
4. `diff --numstat -z --no-renames <merge_base> <head> --`: every file, its counts, `-` for a
   binary, exact paths whatever they contain.
5. The files whose hunks travel: in the order git lists them, while the running total of changed
   lines stays within `MAX_TOTAL_LINES` (40 000) and the file's own within `MAX_FILE_LINES`
   (5 000). The rest keep their counts and say `truncated`.
6. `--literal-pathspecs diff --no-color --no-ext-diff --no-textconv --no-renames
   --unified=3 <merge_base> <head> -- <those paths>`: one patch, parsed by the counts in each
   `@@` header (the rule `rano::patch` states: a removed line whose text begins `-- ` is still a
   removed line). Skipped when nothing travels.

What a user's git configuration can change is turned off by flag, because the reader inherits
whatever environment the daemon or head runs under: colour, external diffs, textconv, renames and
the context size by the options above; `diff.interHunkContext` and `diff.relative` by `-c`. Paths
never come out of the patch text, so `core.quotePath`, `diff.noprefix` and `diff.mnemonicPrefix`
cannot misname one. `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` and
`GIT_COMMON_DIR` are taken off the child's environment: a head started inside another repository's
hooks must read the session's worktree, not that one's.

The patch is read through a pipe and cut at `PATCH_BYTES` (16 MiB) with git killed, and a watchdog
kills git at `DEADLINE` (30 s); either way the answer is what was parsed whole, with `truncated`.
A line's text is cut at `MAX_LINE_CHARS` (400) with `…`, the tool fence's own number: an anchor is
a number, and a minified bundle's one line is not something to quote.

## 5. The message

`letibot_wire::diffnotes::message(worktree, &diff, &notes)` is the one writer. It sorts the notes
by path, then by side (`old` before `new`), then by line; reads each quoted line once per
`(revision, file)`; and writes:

```
Notes on the diff of `pk/75675768/idea-diff-notes-2` against origin/main — 3 notes in 2 files,
at 1a2b3c4d (merge base 82de940d). `new` quotes the line at the head, `old` a line the branch
removed. Each note stands under the line it is about.

crates/bridge/src/diff.rs:46 (new)
    pub fn diff(worktree: &Path, full: bool) -> serde_json::Value {
  the base rule moved to letibot_wire::branch; read through it

crates/bridge/src/diff.rs:61 (old)
    // The merge base is what makes the answer about THIS branch: ...
  gone: say why the newest merge base wins instead

crates/tui/src/app/surface.rs:88 (new)
    pub(crate) const ALL: [Surface; 21] = [
  22 now
```

A quoted line is cut at 200 characters with `…`; a note's own lines are each indented two spaces.
A batch is 1 to 200 notes; a note's text is 1 to 2 000 characters after trimming; a path is at most
1 024. Two notes on one line are two notes, in order.

The first line is fixed and carries the three facts a reader needs to place every quote; the
`crates/...:46` form is one a terminal opens and a model can grep. The corpus gains a `notes`
family (`crates/wire/fixtures/corpus.json`) so letichat's rc checks the same bytes.

## 6. The TUI pane

State, all of it the head's own (`app/branch.rs`): the diff or the sentence why there is none, the
thread reading it (`std::sync::mpsc`, collected by `refresh_branch` beside `refresh_fleet` in
`driver.rs` - the git field's rule: git runs on a thread, never from a paint or a keypress, and a
test can hold the reader down), the cursor, the record of where each stop was drawn, the notes so
far (`Vec<Note>`), and the marked line a note is being typed for. The notes outlive the pane and
go when they are sent.

Rows (`ui/panes/branch.rs`), one screen row per file and per diff line, cut at the width - the
picture `the_pane_draws_the_branch_against_its_base_and_pins_its_picture` pins, with one note
written:

```
branch — topic against origin/main (merge base 2b685f73) · 1 commit · +2 −0 in 2 files

▸ a.txt · modified · +1 −0
    @@ -5,6 +5,7 @@
   5  5   l05
   6  6   l06
   7  7   l07
      8 + l07 and a half
        ✎ should be None
   8  9   l08
   9 10   l09
  10 11   l10
  new.txt · added · +1 −0
    @@ -0,0 +1,1 @@
      1 + hello

1 note to hand over - s hands them to the session as one message, del on one drops it
```

Stops are the file rows and every line row; a note's first row is a stop too, so `del` can name it. A
note's words wrap whole under its line, continuation rows indented to the note's text column - the
one row in this pane never cut to the width, because it is the operator's own. An added line is
`Role::Added` under a `+` in `Success`, a removed one `Role::Removed` under a `-` in `Failure`, a
note `UserAccent`. A path that does not fit keeps its END - `…` where the head went, then the
file's name, and in the marked line's foot the line number: a reader needs the name and never the
first directories. Both gutters are as wide as the widest line number, so the text column stands
still. While the diff is being read the pane says so; when the folder is no repository, or has no
base, it says git's sentence in full.

Keys, from the surface's table:

| key | does |
|---|---|
| `↑ ↓`, `pgup/pgdn`, the wheel | move, page, scroll |
| `c` | marks the line under the cursor; the foot says `note for <file>:<line> - type it, enter adds it, esc drops it` |
| typed text + `enter` | adds the note for the marked line (the pane does not own Enter, like the picker and the rooms) |
| `s` | hands the batch to the session: one prompt through `App::prompt_line`, the door every typed line leaves by; the pane closes, and the conversation is where the answer arrives |
| `del` | on a note's row, drops it |
| `f` | reads the branch again (a commit made since the pane opened) |
| `?` | the key card |
| `esc` | a marked line is dropped first; then the pane closes |

`c` and not `n`, `f` and not `r`: a letter means one act on every surface
(`every_pane_keeps_the_verb_table`), `n` is the rooms' search step and `r` the queue's restart.
And `s` is the skills pane's own `Act::Hand`, because handing something to the session is one act:
there a skill's body, here the batch.

While a line is marked, the pane's letters wait: every plain-letter binding carries
`Guard::EmptyComposer`, and the pane's guard reads the composer as occupied while a note is being
typed, or the first letter of "should be None" would be `s`. Enter with text and no marked line
holds the line and says what `c` does. `s` with no notes says so. A batch whose notes were read at
a head that has moved is refused by the message writer (D4): nothing is sent, the notes stay, and
`f` reads again.

What the pane joins, as every new screen does (AGENTS.md, "Patterns that recur"): the `Surface`
enum and its exhaustive tables (`bindings`, `is_list`, `short_name`, `key_name`, `verb`, `about`,
`open_surface`), the Esc-close block (`key_surface`), the scroll guard and the wheel router
(`Target::Surface`), the click tables (`hits.rs`, `mouse.rs`), the `?` card, `/help`'s rows and the
three tests that walk `Surface::ALL`.

## 7. Tests, red first

One commit per step, each with its test written first and seen red on lab1x2 (`rcheck-iso.sh`, the
per-crate log surviving at `/tmp/rcheck-<id>-<crate>.log`) before the code that passes it was
kept. The wire step's red run named thirteen failing tests and forty passing; the generated
TypeScript and schema, written by hand where the generator could not run, matched it byte for byte.

1. **wire.** `branch::read` on a fixture repository: a branch of two commits over `main` answers
   the merge base, the counts, one `BranchFile` per changed file with its status, and hunks whose
   line numbers are the file's. A local `main` behind `origin/main` is not the base. A folder that
   is no repository, and a branch with no base, are the two sentences. A file over
   `MAX_FILE_LINES` keeps its counts and says `truncated`. The notes: the corpus's `notes` family,
   a note on a line that is not there, a batch over 200, a moved head.
2. **head-api.** `GET …/diff` over a fixture repository answers the contract (`check("BranchDiff", …)`)
   and is the owner's alone; `POST …/diff/notes` sends ONE prompt whose text is the corpus's
   message, as the fake provider's last request shows, and answers after the daemon's `Accepted`;
   `head_moved` sends nothing; a bad note names itself.
3. **TUI.** `/branch` opens the pane and it draws the fixture's rows (pinned as the picture above);
   `c`, a typed line and Enter add a note and draw its row; `s` yields one `Action::Prompt` whose
   text is the same message, the notes are gone and the pane is closed; `del` drops the note; Esc
   drops the mark before the pane; a moved head is refused and `f` reads again; a folder that is no
   repository says so; and the tests that walk `Surface::ALL` hold for the new surface too.

## 8. Not in this package

- letichat's diff notes UI (its own rc, after the v0.9 full6 swap); it reads the two routes and the
  generated types.
- The split layout of `/diff` for the branch pane; a `/` filter over its rows; Enter opening the
  file at the line. The pane draws unified rows because the anchors are the point.
- A note on a file outside the diff. The routes accept one (the line must exist), the pane offers
  only the lines it drew.
