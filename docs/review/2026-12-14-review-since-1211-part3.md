# Review 3: `a7d5c6655~1..9c2a570f5`

Read-only review of 43 commits. Line numbers are at `9c2a570f5`. Nothing was built or run.

Count: critical 0, high 0, medium 4, low 6.

## Medium

### M1. `StopBy::Unsaid` does not survive the row. Every "unsaid" stop is written and read as `person`
- Commit: `ee8567e6c` (adds `Unsaid`), interacting with `f6238f8fe` (`TaskSlot::kill` stores the word).
- Where: `crates/tools/src/builtins/task.rs:1299` (`from_word`) and `crates/harnessd/src/harness/children.rs:538` (`TaskSlot::kill`).
- What is wrong: `as_word()` gives `"unsaid"`, but `from_word` has no arm for it, so it falls to `_ => StopBy::Person`. `TaskSlot::kill` stores `by.as_word()` and then hands `StopBy::from_word(held)` to `record.killed(..)`. An `Unsaid` stop therefore reaches the store as `person`. `stop_cause()` also reads it back as `Person`. `recorded_status` and `resumable` read the row as "stopped by a person". The round-trip test `the_stop_cause_round_trips_and_its_two_defaults_are_the_safe_ones` (`task/tests.rs:3903`) leaves `Unsaid` out of its `all` list, so it cannot catch this.
- Failure scenario: a daemon-side interrupt whose id carries no tag of ours stops a child. The child is told "the door that stopped it did not say who". Its `subagent_run.stopped_by` row says `person`, and `task_result` says "it was stopped by a person". This is the misattribution the commit says it removes. Finality is the same either way, so nothing is resumed wrongly.
- Fix: add `Some("unsaid") => StopBy::Unsaid` to `from_word`. Add `StopBy::Unsaid` to the round-trip test's list. Give `recorded_status`/`resumable` an explicit `Unsaid` arm, because today `by =>` would say "the daemon stopped it ... can be resumed", which contradicts `is_final`.

### M2. `from_tag` keys on a head *kind*, but real head request ids start with the hub's `h<n>`. Every person's interrupt now reads `Unsaid`
- Commit: `ee8567e6c`.
- Where: `crates/tools/src/builtins/task.rs:1278` (`OPERATOR_HEADS`) and `:1380` (`from_tag`). Callers: `harness/hub_io.rs:460` and `sessions.rs:4878`.
- What is wrong: the commit message and the code comment say a head's client-request id is `"<head kind>-<n>"`. It is not. `Client::next_id` (`sessionlog/src/client.rs:214`) formats `"{head_id}-{n}"`, and `head_id` is minted by the hub as `format!("h{}", g.next_head)` (`sessionlog/src/hub.rs:1854`). An Esc-Esc from the TUI therefore arrives as `h1-7`. Its head is `h1`, which is not in `OPERATOR_HEADS`, so the result is `StopBy::Unsaid`. Before this commit it was `Person`. The tests (`task/tests.rs:3989-3992`) assert on invented ids (`tui-42`, `remote-7`), so they pass while production never produces those ids.
- Failure scenario: the operator interrupts a parent session from the TUI. `stop_children(StopBy::from_tag("h1-7"))` stops each child with `Unsaid`. Each child is told "the door that stopped it did not say who". Grandchildren get `unsaid-<short>` ids and the same words. Because of M1, the row ends up `person`, which is right only by accident.
- Fix: decide the actor at the hub, not from the id. `hub.submit` already resolves the head, and `kind_of(head_id)` / `Role` is available there. Either carry the role on `QueuedCommand` / `CommandKind::Interrupt`, or rewrite the id to `"{kind}-{n}"` at submit. Change the tests to use ids that `Client::next_id` actually produces.

### M3. `kill()` labels any non-owner as `Ancestor(self)` without checking ancestry
- Commit: `f6238f8fe` (also `60901c612`, `921482e5c`).
- Where: `crates/harnessd/src/harness/children.rs:4888-4908` (`HarnessTaskRunner::kill`). Reached from `crates/tools/src/builtins/jobs.rs:1681` (`Actor::Session => r.kill(handle)`).
- What is wrong: `slots` is the tree's shared list (`children.rs:2649`, passed down as `tree_slots` at `:6749`). `children()` lists every slot in the tree, and `pick_child` resolves any handle in it. A slot not owned by the caller is filed as `StopBy::Ancestor(self.base.session_id)`, and nothing checks that the caller is actually above the child.
- Failure scenario: depth-1 child A calls `job_kill` on its sibling B, or a grandchild calls it on its own parent. Both handles are in the shared list. B's row reads `ancestor:<A>`, and `recorded_status` says "it was stopped by `A`, a session above its parent". The relation is false (sibling) or inverted (descendant). It is also final, so B cannot be resumed.
- Fix: walk `slot.owner` up the tree and use `Ancestor` only when `self` is on that chain. Otherwise either refuse (supervision says only an ancestor may stop a child) or record a separate `Session(actor)` cause that is not labelled "above its parent".

### M4. A review request with no merge base prints broken git commands, and red-target reviews always hit this path
- Commit: `a973072bd` (building on `2b126c864`).
- Where: `crates/harnessd/src/mergequeue/review.rs:971-985` (`request_of`) and `crates/tools/src/gatekeeper.rs:401-440` (`native_policy`).
- What is wrong: `request_of` sets `base_sha` to `""` whenever `the_base_now` is `None`. That is every `ReviewKind::Target` row, and any branch whose `merge-base` fails (target ref missing locally, sha gone). Only the new base/range lines in `review_prompt_with` handle the empty case. `native_policy` still interpolates `req.base_sha` into rule 1 and the command shapes, which then read `git diff ...<head>`, `git diff --stat ...<head>` and `git log --oneline -5 ..<head>`. In the reviewer's clone, which is at `<head>`, those mean `HEAD...<head>` and `HEAD..<head>`: an empty diff and an empty log. The same empty base also reaches the `review_brief` plugin hook (`plugins/hook.rs:726`) and `Verdict::for_request` / `render` (`gatekeeper.rs:106`, `:119`). Before `a973072bd`, these all got `r.base_sha`.
- Failure scenario: `main` goes red. The red-target reviewer is told "`git diff ...9f2c1ab` is the change", runs it, and sees nothing. A `review_brief` layer that builds `git diff {base}...{head}` gets an empty base. The rendered verdict shows `base` blank.
- Fix: keep the label and the commands separate. Pass a `diff_from` (the fresh merge base, or else `cut_from`) to `native_policy` and to the plugin entry, and keep the empty-vs-set distinction only for choosing the label. Alternatively, make `native_policy` use `req.cut_from` when `base_sha` is empty.

## Low

### L1. `reviewed_base` is left behind when a verdict is cleared by a `Move`
- Commit: `e5a73765e` / `2b126c864`.
- Where: `mergequeue/review.rs:1878`, `mergequeue/serve.rs:1700`, `mergequeue/serve.rs:3308`, `mergequeue/verbs.rs:423`. Each of these clears `reviewed_sha`/`verdict` but not `reviewed_base`. The three SQL paths in `tokencore/src/store/queues.rs` (`:1302`, `:1473`) do clear it.
- Failure scenario: a branch moves after its verdict (`serve.rs:1700`) and goes back to `waiting` with `reviewed_sha = NULL`, but `reviewed_base` still holds the old base. Nothing reads the column yet, but the first reader to use it will see a base for a verdict that no longer exists.
- Fix: add `.clear("reviewed_base")` beside every `.clear("reviewed_sha")`.

### L2. A `!` line from any attached head is now recorded as a person's act
- Commit: `75e756ff6`.
- Where: `harness/opshell.rs:126`, `:169` and `bangrun.rs:133` (`invoke_as_person`). The server accepts `ClientFrame::OperatorShell` from any seated head with no role check (`sessionlog/src/server.rs:1946`).
- Failure scenario: a peer-role connection (not `tui`/`remote`/`acp`/`editor`) sends `!job_kill <child>`. The child is recorded as `StopBy::Person`. Before this commit, its own child was recorded as `Parent`.
- Fix: carry the head's `Role` on `CommandKind::OperatorShell` and choose `invoke_as_person` only for `Role::Operator`. Use `invoke_operator` (`Unsaid`) otherwise.

### L3. The pinning test cannot fail in the case its doc says it guards
- Commit: `ee8567e6c`.
- Where: `harness/tests/children.rs:4930` (`the_operator_heads_are_the_roles_an_operator_attaches_as`).
- What is wrong: the doc says "a fifth kind added to either side fails HERE". If `Role::of` gains a fifth operator kind, the test still passes: it checks `OPERATOR_HEADS` against `Role::of`, plus a fixed list of four other names. M2 also makes the list the wrong discriminator.
- Fix: if this design stays after M2, expose the kind list from sessionlog as a const and assert set equality.

### L4. `SubagentView::said` can never clear `answer` or `prompt`
- Commit: `2fbbb3458`.
- Where: `crates/sessionlog/src/view.rs:335-375`.
- Failure scenario: a child answers (`done`, answer A) and is later woken (`running`, `answer: None`, `prompt: ""`). The daemon's snapshot row reads `running` and still carries answer A and A's first line as `prompt`. A late head attaching from the snapshot draws a running child with an old answer. `facts` reads state only, so the count is unaffected.
- Fix: clear `answer` when the state moves to a non-terminal word, or add an explicit "cleared" marker to the event.

### L5. The door census test mostly checks its own table
- Commit: `9712af706` / `7957155fa`.
- Where: `harnessd/tests/a_finished_child_is_not_counted_running.rs:242-318`.
- What is wrong: `the_census_names_every_door_and_where_its_row_is_said` compares the file's own `place_of` against a literal list. `ALL_DOORS` is a hand-kept array, so a new `Door` variant added to `place_of` but not to `ALL_DOORS` compiles and is never exercised. The `children.rs:1878`-style line references rot on the next edit.
- Fix: derive `ALL_DOORS` from the enum (strum, or a `match` that must be exhaustive) and drop the line numbers.

### L6 (unverified). A parked child that is interrupted may keep its parent row on `running` or `stopping`
- Commit: `fdafa084f`.
- Where: `harness/children.rs:2316` (a park now says `running` and settles nothing) and `harness/limit.rs:282` (`interrupt_a_park` returns `Outcome::Failed` without running a turn through `a_child_turn_ended`).
- Hypothesis: before this commit, a park ended the row with `failed`. Now the row stays `running`. A `job_kill` on a worker-held parked child goes through the hub's `Interrupt` arm, which lifts the park, but no later-turn ending is said for the child. The parent's row may stay `stopping`/`running`, and `still_there` keeps counting it. Worth one test: park a child, `job_kill` it, then assert the parent's row and the slot settle.

## Checked and fine
- `Actor` plumbing in `ToolRuntime::run`: every entry point (`invoke`, `invoke_operator`, `invoke_as_person`) carries a fixed actor, and the remaining `invoke_operator` callers (pr-watch, plugin-arm, restart-monitor) never reach `job_kill`.
- `route_subagent` with `Actor::Unsaid`: an unknown id still goes on to the host's jobs. An ambiguous or exact child is refused with nothing stopped.
- `TaskSlot::kill` keeps a final cause over a later non-final one, and the record write happens outside the lock.
- `StopBy::interrupt_id` / `from_tag` round-trip `ancestor-<short>:<actor>`, and session ids hold no `:`.
- The v70 migration (`reviewed_base`) is additive, guarded by the table, and appended last in `REVIEW_COLUMNS`, so the index 28 read is correct. The `floor.rs` arm is `Additive`.
- `verdict` stamps the head the reviewer was given (`judged_sha`). The approval now carries that sha into `approved_sha` instead of a head nobody reviewed, and the "moved" note is correct.
- `/models` moments: `ModelsWhen::TurnEnd.word()` = `turn-end` is parsed back by `of_word`. `apply_a_models_line` narrows to `OnCompaction` the same way `Sessions::slash` does.
- The `say_a_later_turns_ending` refactor: both the worker door and the own-thread door go through it, it returns `None` when no turn ran, and `an_ending_has_been_said` is still called for done/failed.
- TUI child page: `wait_for_session` clears `child_page`. Esc on a page leaves before the scrollback/climb arms. `submit` holds the line. `settle_the_child_page` re-enters through `enter_child`. The window builder clears the click tables.
- The `Trip::Child` store door: the server answers a held hub with `Sessions{created}` and no restore, and `frames.rs` skips `resuming` for child trips.
- Removing the secret card's put-away state: every reader of `secret_away` was removed. Esc now sends `Secret{secret: None}`, the same frame as Ctrl-C, and the `!` run Esc arm still comes first.
- `queued` row click / `p` read the brief. `no_session_yet` no longer includes `stopping`, which is now handled by Enter through the store door.
