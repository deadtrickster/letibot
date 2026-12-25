# Review - follow-ups on 6d14aaf36 ("harnessd: a rolling fold plans each pass by the door's own count, ...")

An independent code review of `6d14aaf36`, read after it landed. Verbatim, with its severity
labels; the fixes are one commit per finding, listed under "Decisions" at the end.

## Findings

1. MEDIUM. A refused single-group pass ends the whole fold without a re-plan. In
   `crates/turn/src/compaction.rs`, `fold_rolling` does `let single = next == at + 1;` then `if single
   || replans > MAX_PASS_REPLANS { return Err(RollingFailure::Refused{..}) }`. By then the refusal has
   already updated `door.window` and `door.ledger_per_door`, so re-planning would clip the bodies
   smaller (`ceiling_here = room / n`). `rolling_failed` maps this to `HarnessError::Setup`, which
   `context_refusal_of` does not retry. Fix: when `single`, re-plan at least once after the ratio or
   window changed. Treat it as terminal only if the re-plan produces the same request.

2. MEDIUM-LOW. The in-place gate in `crates/harnessd/src/harness/wall.rs` `fold_at`
   (`plan == NotOverrun && !door_holds(prefix, door_window, sent_len(), in_place_cap() + ASK_ROOM)`
   leads to `plan_cut`) reserves 22000 door tokens. The in-place turn is actually sent
   `summary_output_tokens(Some(budget))` = budget.tokens + 8000, which is under 20000 on windows up
   to ~100k. The old path admitted `resident + 8192 + thinking`. Folds that used to run in place in a
   4-6k band now become cut folds. Fix: reserve what the in-place turn will actually request (the
   same function), so previously-ok in-place folds stay in place.

3. LOW. `summarise_one` now sets `engine.salvage = SalvageBudget::new(1)` per pass. It used the
   session budget (default 3), and it is also used by the two-half path (`summarise_first_half`).
   Restore the session's salvage budget per pass, or at least 3.

4. LOW. `meter_compaction` mixes units for cold-wake: `warm.rs` passes
   `ledger_before = self.session.ledger.len()` (raw ledger) while after = `sent_len()` (includes the
   late block). Pass the same basis on both sides (`sent_len()` before the fold).

5. LOW. In `fold_rolling`, `ceiling_here = room / n` uses ledger units as a byte ceiling
   (`clip_oversized` compares `payload.len()`): convert properly. In the `fold_at` pre-check, `beside`
   adds MIN_SUMMARY_TOKENS (door tokens) to ledger units without converting: convert it.

6. NIT. `RollingDoor::ledger_of` / `door_count` cast u128 to u64 with `as`: saturate instead. Also in
   `fold_rolling`, `items.len() != per_item.len()` returns `Ok(Harvest::default())`: make it an error.

## Decisions

One commit per finding, on `remote/84059027` over `6d14aaf36`. Every fix was shown red at the code
it replaces and green after it.

1. `85ff158ad` - turn: a rolling fold plans a refused one-exchange pass again under the door's
   numbers. Taken as written, with the "same request" test made concrete: `evict::clip_oversized`
   replaces a body over the ceiling whole, so two ceilings over one slice make two requests only
   where they stub different bodies; the re-plan is terminal when it is the same slice with the same
   bodies stubbed, or a longer one. One thing the finding did not say and needed: the pair the fold
   planned by after a refusal was the door's count paired with the slice BEFORE the clip, which on a
   pass of parallel reads is twice the prompt sent - the door then read as counting half the tokens
   it does, the room grew, and the re-plan was the same request after all. `summarise_one` now
   reports the scratch's ledger count on the attempt the door answered or refused, and that is what
   the pair is made from. Tests: `fold_refused_pass` (byte vocabulary, a scripted door) - a refused
   exchange lands on its re-plan; a door refusing the re-plan with the window it was planned under
   ends the fold after two asks with `single`.

2. `c98670f8a` - harnessd: the in-place gate holds back the cap the in-place turn is sent. The
   budget is sized before the plan is judged and the gate reserves `summary_output_tokens` of it plus
   `ASK_ROOM`; `in_place_cap` is deleted rather than left beside it (I36). Test:
   `fold_failures::a_fold_the_window_admits_in_place_stays_in_place_when_the_door_holds_the_request`
   - a door counting one token a byte, 19,000 to spare over the conversation: one request in place,
   carrying the whole conversation, with the budget's own cap. At the old gate the same session was
   cut, and the cut fold had no plan (a window that small holds no slice) and failed.

3. `634746707` - turn: a summary pass is salvaged on the session's cap, fresh per pass. "Restore
   the session's salvage budget per pass" read as: each pass opens with the session's `cap` and a
   streak of its own, and the session's streak is neither grown nor spent by the fold (the restore
   the commit already had). The in-place record keeps its one salvage in `compact_turn`: it runs on
   the session itself. Test: `fold_failures::a_pass_that_answers_empty_twice_is_asked_a_third_time_
   and_the_fold_lands` - the two-half fold's first half lands on its third ask.

4. `fc2bbad9a` - harnessd: the cold-wake fold is metered on the sent prompt on both sides. Taken as
   written. Test: `fold_failures::a_cold_wake_fold_is_metered_on_the_sent_prompt_on_both_sides` - a
   session with a late block; the compaction event's `before_ledger` and `after_ledger` are both
   `sent_len()`.

5. `b1b1ba0d6` - turn, harnessd: a pass's ceiling is its room in bytes, and the shortest record its
   ledger cost. The ceiling is `room / n` in ledger units times `bytes_a_ledger_unit`: one on a byte
   vocabulary, `CHARS_PER_TOKEN` on a real tokenizer's (the tree's one rule of thumb; it errs
   toward smaller prompts). `fold_at`'s pre-check holds back `Harness::shortest_record()`,
   `MIN_SUMMARY_TOKENS` through `fold_ledger_for_door`, in `beside` and in `floor`. Tests: a unit
   test of `pass_ceiling` on both vocabularies, and
   `fold_failures::the_shortest_record_is_held_back_at_its_ledger_cost`. The second is a test of the
   conversion and not of a fold, deliberately: in place the pre-check bites only within a few
   thousand of the target, and at four bytes a token the in-place gate (finding 2) already refuses
   every such request before the pre-check is reached, so no fold on this fixture shows the
   difference. The effect on a live session is a tail fitted to 6,000 fewer ledger units and a
   refusal up to 6,000 earlier on a byte ledger - both in the direction of the wall the fold is
   held to.

6. `32dcd4f15` - turn: a door's two counts saturate, and a fold costed against the wrong history
   refuses. The mismatch is a new `RollingFailure::Mismatch { items, sized }` rather than an
   `Other(TurnFailure)`: no turn failure says it, and the daemon's sentence for it names the fault as
   its own. Tests: `fold_room::a_doors_two_counts_never_wrap` and
   `fold_refused_pass::a_history_and_costs_that_do_not_line_up_refuse_the_fold_before_asking`.

Noticed and not changed: `instruments::operator_compaction` meters the operator's `/compact` on
`ledger_len()` on both sides - a consistent pair on a different basis from the three automatic
doors, which count the sent prompt.

Tests: `letibot-turn` lib (`compaction::fold_room`), `fold_refused_pass`, `rolling_fold`,
`compaction`, `fold_live_bytes`, `giant_items`; `letibot-harnessd` lib under `fold` (79), and the
`fold_fits_the_door` and `wall_refusal` integration suites. `check-fmt.sh` and clippy `-D warnings`
on both crates, all targets. The series is rebased onto main `350076bb2`.

## On lab1x1, after the rebase

Two tests were reported red there with 6d14aaf36 on main and green without it. Both measured on this
box, in a detached worktree at `350076bb2` for the "without":

- `letibot-turn` `session_key::a_completion_request_names_the_session_it_belongs_to` fails the same
  way at `350076bb2`: `the vocabulary must load: Load { .. }`. The box's GGUF is one shard of a
  six-shard split model, which this build cannot load (`present_gguf` says so and the other GGUF
  tests skip on it); `session_key` loaded it unconditionally. Not the compaction change. The test
  now asks the apparatus first (`002888a88`): said and skipped on a box without a loadable
  vocabulary, a failure under `LETIBOT_REQUIRE_APPARATUS=1` in the tree's own words.
- `letibot-harnessd` `kept_jobs::a_childs_host_job_is_kept_by_a_restart_and_its_end_reaches_the_
  child_that_comes_back` alone is green on every tree, 10/10 on the branch and 10/10 at
  `350076bb2` (both under a delegated cgroup scope; in a plain seat the apparatus is missing and
  the test skips). In the whole `--lib` run at the default thread count under that scope it is a
  different matter: main `350076bb2` 0 of 3 red, this branch 4 of 4. The cause is the binary, not
  the fold: `kept_jobs` holds `serial_stamps` and opens its child with the job's scratch placed from
  `$XDG_DATA_HOME` as read at open, while `fold_failures`' `OwnBox` tests - new in the series - move
  `HOME` and the `XDG_*` dirs under `EnvGuard` beside it; the file lands under a root that test
  deletes, and the restart keeps nothing (`the kept job's row`). `serial_stamps_still_env` holds
  both locks, stamps first (`6c2ff74eb`); with it 0 of 3.
