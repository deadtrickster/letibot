# Suggested next sessions

Status: built by package `idea-suggest-next`. The idea (from the agent-tools report): the box
already holds the facts about what needs doing; a session should not have to look for work, and
the operator should not have to invent briefs. A small engine reads those facts and offers up to
N ranked proposals, each with a ready brief and a suggested model/placement. **Nothing here ever
starts a session.** Starting one is an explicit act by a person; this only offers.

## Where it lives

- The engine: `crates/harnessd/src/suggest.rs`. Pure over its input (`&Store` + paths + a live
  session set + `now_ms`), so the daemon, the bridge and a test can all call it. The suggestion
  type rides the wire: `letibot_sessionlog::event::Suggestion`.
- The daemon answers a head: `ClientFrame::ListSuggestions { n }` →
  `ServerFrame::Suggestions { at_ms, suggestions }`, through
  `SessionSource::suggestions(session_id, n, live)` (default: empty; harnessd implements it).
- Additive wire the established way: `FEATURE_SUGGESTIONS = "suggestions_v1"` in `Caps.features`,
  echoed in `ServerFrame::Features`, added to `DAEMON_FEATURES`. A head asks only after the echo
  (`App::accepts`), so an old daemon never receives a frame it cannot parse, and no
  `PROTOCOL_VERSION` bump is needed.
- head-api: `GET /v1/suggestions?n=` (owner-only, like `/v1/attention`), additive route.
- The TUI board pane (`todos`): the suggestions appear as rows under a
  `suggested next sessions` heading below the repo's TODO section, as `RepoRow`s - the cursor
  stops on one and unfolds its brief. rano's `TodosPane` struct is untouched; the rows are the
  head's.

## The four sources, exactly

1. **Board rows waiting on nothing.** For every non-archived session in the store that is NOT
   live, its board rows that are open (`pending`/`in_progress`) with no `needs` edges and no
   `when`. A live session works its own board; a gone session's unblocked open row is unclaimed
   work. Author does not matter: what makes the row claimable is that nobody is left to claim it.
2. **Open TODO rows in `TODO.md` and `docs/TODO*.md`** of every workspace root the caller names.
   Open rows are org checkbox items marked `[ ]` (a `[~]` row is being done), plus the plain
   `- R<digits> ...` bullets this repo's INDEX uses. `~` is expanded the same way the pane's own
   reader reads marks.
3. **Failed gates with no owner.** From the queue tables:
   - a `target_health` row in state `red` - an emergency by definition, and its red-tip review
     row is authored by nobody (`session_id` empty by construction), so it is always offered;
   - a `merge_queue` row in state `failed`, `timed_out` or `conflict` whose author (the review
     row's `session_id`) is empty, or is not in the live set. `blocked` is left out: it says the
     gate's infra failed, which is a re-run, not a work session.
4. **Follow-ups in gap docs.** Files named `gap*.md` under each root's `docs/`, plus any dir in
   `LETIBOT_GAP_DIRS` (colon-separated, `~` expanded - that is how the operator's
   `~/letibot-build/design` joins without the repo naming a home path). A follow-up is a top-level
   `- ` bullet under a `## ` heading, markup stripped.

## Rank (simple, on purpose)

`blocks` first, then age, oldest first; then id for a stable total order.

- board row: `blocks` = open rows on the SAME board whose `needs` name this row's content;
  `age` = since the session's last activity.
- todo file row: `blocks` = other open rows in the same file citing this row's `R<digits>` id;
  `age` = file mtime.
- red target: `blocks` = the repository's still-open merge rows (`queued|gating|blocked`) - they
  all land behind the fix; `age` = since the health was checked.
- failed merge row, gap row: `blocks` = 0; `age` = row `updated_ms` / file mtime.

Then `take(n)`. `n` defaults to 5; the head-api clamps to 1..=20.

## The brief, the model, the placement

Each suggestion carries a ready brief: what the fact is (quoted row / branch+sha / file+line),
where it lives, how to re-check it is still open, and for gates the failing step's command with
the tail the queue stored. A person pastes it into a new session.

`placement` is `host worktree off origin/main` for every source in v1 - the convention packages
already run under. `model` is the caller's default model, except a row whose text names
`tui|protocol|wire|wasm|store|schema` gets the caller's strong model when it names one. A real
placement/model picker is the `idea-start-placement` package's turf, not this one's.

## What this is not

- Not a scheduler: nothing starts, reorders or claims. The pane and the API are reads.
- Not a board: no new table, no new store writes. Every fact is one the box already keeps.
- Not smart: the rank is blocks-then-age; the model rule is one keyword line. Both are meant to
  be replaceable by better rules behind the same shape.
