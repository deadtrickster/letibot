# Review 2: `729b22a10~1..15cd38678` (45 commits, 80 files)

Read-only review. No build or test run. Line numbers are at `15cd38678`.

Count: 1 high, 5 medium, 7 low.

## High

### H1. Rolling fold passes leave no room for the summary to be written
- Commits: `f277afaaf` (plan), `43dffe76c` (wired into the overrun path)
- Where: `crates/turn/src/compaction.rs:1795` (`rolling_room`), `plan_rolling` just below it
- What is wrong: `rolling_room = window - prefix - CARRY_ROOM(12k) - ASK_ROOM(2k)`, and each pass is packed until its slice reaches that room. Nothing is held back for the model's output. The two-half plan it replaces held back `WRITE_ROOM` (16k) plus `CUT_MARGIN` (8k) for the same summary turn (`plan_cut`). From pass 2 on, the carried record takes up to 12k of the 12k `CARRY_ROOM`, so prompt plus slice comes to about the whole window and the record has almost no room to be written in. Pass 1 has only about 12k free, which is less than `WRITE_ROOM`. `per_item` is also in ledger units, not real tokens, so with no margin a pass can be over the window before anything is written.
- Failure: a session whose history is longer than two windows (the only case that reaches this path) runs the rolling fold. Pass 2 is sent about `window - 2k` tokens with `max_tokens` up to the summary budget. llama-server cuts the record short at context or rejects it, and a metered provider rejects `input + max_tokens > context`. Then either `summarise_one` fails and the whole fold fails (the session stays over budget and cannot compact), or the record comes back truncated and each later pass carries a damaged record forward. `crates/turn/tests/rolling_fold.rs` uses a stub answerer, so it cannot catch this.
- Fix: take `WRITE_ROOM + CUT_MARGIN` (or `summary_budget`'s output size) out of `rolling_room` as well, and add a test asserting `slice + CARRY_ROOM + ASK_ROOM + write room <= window` for every pass.

## Medium

### M1. Programmatic `/models` between turns becomes a 5-minute card, and the reply says ok
- Commits: `c3d024517` (root), `b5a9b92f7` (child)
- Where: `crates/harnessd/src/sessions.rs` (the `ModelsSet` arm, `ask_when_between_turns` gate), `crates/harnessd/src/harness/switch_ask.rs:840`, `crates/harnessd/src/harness/children.rs` (`ChildCommand::Models`)
- What is wrong: any plain `models NAME` line that arrives while no turn runs now poses a card and returns `ok: true` with "not made yet", whenever `a_head_can_answer` is true. That includes a deciding head, or for a child an escalation to its root. The door does not look at who sent the line. b5a9b92f7 says outright that `leticode_model` (bridge, `head.rs` `set_model_within`) is now asked too. `set_model_within` treats `ok` as success.
- Failure: a seat calls `leticode_model s glm` and then `leticode_send s "..."`. `leticode_model` returns Ok, the card sits on the operator's TUI for `WHEN_PATIENCE` (300s), and the prompt's turn runs on the old model. If nobody answers, the switch lands 5 minutes later, in the middle of or after the work the seat meant for the new model. Also, if a turn starts before the card is answered, the answer is read with the between-turns meaning against a running turn.
- Fix: ask only for a line from an operator head (`voice.is_operator()` or the TUI client id), and switch at once for seat and bridge identities. Or return `ok: false` / a distinct "pending" status so the bridge does not report success.

### M2. A daemon close downgrades a person's or a parent's final stop to a resumable one
- Commit: `fc8e9dc21`
- Where: `crates/harnessd/src/harness/children.rs` `stop_all` (line 5734) via `stoppable_children` (it filters only `has_exited`), then `kill_by` (4917), then `slot.kill(by)`, then `record.killed(by)`, then `stop_subagent_run`
- What is wrong: `stoppable_children` does not skip a slot that is already killed. `kill_by` re-submits the interrupt and `slot.kill(by)` overwrites both the slot's `stop_by` byte and the row's `stopped_by` with the newer cause.
- Failure: parent P `job_kill`s child C, so the row is `killed` / `parent` (final). C is still winding down, for example blocked in a long tool call, so its thread has not exited. P is then closed (head `/close`, `leticode_stop` or the reaper), which runs `stop_all(DaemonClose)`. C's row becomes `daemon:close`, and `task_resume` now brings back a child its parent deliberately killed. The same thing happens to a `person` cause.
- Fix: in `kill_by`, when `slot.was_killed()`, do not overwrite the cause (return "already stopping"), or filter killed slots out in `stoppable_children`. Also make `stop_subagent_run` refuse to replace a final cause (`WHERE stopped_by IS NULL OR stopped_by LIKE 'daemon:%'`).

### M3. A child stopped between turns reads the cause from its slot, not from the interrupt, so grandchildren still end up `parent`
- Commit: `7512405ef` (incomplete next to `fc8e9dc21`)
- Where: `crates/harnessd/src/harness/children.rs:1936` (`ChildCommand::Stop`), and the hold exit at ~1745
- What is wrong: the turn doors (`hub_io.rs`, the `turns.rs` retry waits, the court arm in `sessions.rs`) read the cause with `StopBy::from_tag(client_request_id)`. The child's idle serve loop reads `turns.slot...filter(was_killed).map(stop_cause)` and falls back to `Parent`. Two gaps: (a) `kill_by` submits the interrupt first and calls `slot.kill(by)` only after `Accepted`, so the child thread can take `Stop` before the mark and record `Parent`. (b) A reopened or resumed child has no slot at all, so it always records `Parent`.
- Failure: this is the incident the series was written for. The reaper closes root P. P's idle child C (parked holding for its own children, or reopened after a restart) gets `daemon_close-…`. C stops its children with `Parent`, so the grandchildren are final and not resumable.
- Fix: carry the request id through `child_command` (it is in `asking`) and use `StopBy::from_tag(id)`, as the other doors do. Use the slot only when the id carries no tag.

### M4. A head's `/close` and `leticode_stop` record the children as `daemon:close`
- Commit: `fc8e9dc21`
- Where: `crates/harnessd/src/sessions.rs:3734` (`Sessions::close` calls `h.stop_children(StopBy::DaemonClose)`), and `:693` (court closed out)
- What is wrong: `Sessions::close` serves `Work::Close`, which `daemon.rs:585` documents as "the session a head closed", and which `reap_pass.rs` says is "the same close a `leticode_stop` is". 687ccedad's own message says `close_session` carries no cause and a person's act must not be written as the daemon's, yet fc8e9dc21 hard-codes `DaemonClose` in that same arm for the children.
- Failure: the operator closes a planner session to stop its subtree. Every child row reads "the daemon stopped it while it was working (daemon:close)" and is resumable. A reopened planner then `task_resume`s work the operator deliberately ended, and `task_result` tells the model a false actor.
- Fix: pass the cause into `Work::Close` (reaper `DaemonClose`, head or bridge `Person`) and use it in `Sessions::close`.

### M5. `--continue` now picks any `package` root in the folder, not the operator's conversation
- Commit: `89c924c16`
- Where: `crates/harnessd/src/cli.rs:3887` (`newest_in_folder`), and `scripts/letibot` (`--latest-session --any-origin`)
- What is wrong: the new rule keeps every top-level row except children, `is_daemon_helper` rows and `one_shot`. It drops both `is_operators` and the `package`, `queue` and `old package row` exclusions, and takes the newest by activity. Every `leticode_start` / `--parent-seat` root in the same workspace now qualifies.
- Failure: the operator has a conversation in `~/Projects/x`. A cc seat on the same folder then starts a leticode session there. `letibot --continue` (and `--restart`, which uses the same pick) reopens the seat's session, puts the operator's typing into an agent's package, and `--restart` restarts that daemon. `nothing_to_continue` also still talks about "a package's" rows as hidden, which no longer matches the rule.
- Fix: prefer `is_operators` rows, and fall back to `package` roots only when no operator row exists in scope. Or restrict the fallback to `--parent-seat` roots whose seat is the bridge of a person's own session.

## Low

### L1. `drop_setting` removes a `PendingSwitch`'s own row
- Commit: `360fda77c` (registry row sync in `SwitchAsk`)
- Where: `crates/harnessd/src/harness/switch_ask.rs:179` (`sync_pending_row`), `crates/sessionlog/src/registry.rs` (`drop_setting`)
- What is wrong: the doc says it "drops only what it wrote", but `drop_setting` removes by key (`MODELS_PENDING_KEY`), which is the same key `SwitchWhen::row(pending_switch)` publishes.
- Failure: a `turn-end` switch is pended, then a `next-round` shortcut is stashed, and `resolve()` or `clear()` runs. The row is dropped while a pended switch still waits. The head loses its pending line and its `cancel` shortcut, and the parent's `task_result` says nothing is waiting, until the next full republish.
- Fix: after the drop, republish the `PendingSwitch` row if one exists, or let the harness decide.

### L2. The `task_result` model clause pairs an old `model_taken` with the current model
- Commit: `3f16e5908`
- Where: `crates/harnessd/src/harness/children.rs:5373` (`child_model`)
- What is wrong: `taken` is used whatever `t.model` is. `set_provider_now` is also reached by `turn_model` / `end_turn_model` and by the fleet local switch, none of which calls `note_model_taken`.
- Failure: during a per-turn model override, the clause says "on X since 22:41 (turn-end)", where the time and the moment belong to a different switch.
- Fix: drop `taken` unless `t.model == wiring.model`.

### L3. `closed_by_daemon` reads and then writes without a guard
- Commit: `687ccedad`
- Where: `crates/harnessd/src/subagent_record.rs:433`
- What is wrong: the read sees `running`, and the write is an unconditional `stop_subagent_run`. A slot's `killed(Person)` or a settle from another connection or thread can land between them. The comment's claim of "one handle" does not make the pair atomic.
- Failure: a person's stop lands between the read and the write, and the close then overwrites it with `daemon:close`, making the child resumable.
- Fix: `UPDATE … WHERE child_id = ?1 AND state = 'running'`.

### L4. Enter on a `stopping` child is based on a false premise
- Commit: `a9f4efe53`
- Where: `crates/tui/src/app/keys/panes.rs:511`
- What is wrong: the commit and the doc say "a stop closes nothing, it only ends the thread". Ending the thread drops `ChildSessionGuard`, which runs `registry.remove(id)` (`children.rs` around line 1230), so the session goes away. 7cda3cf9c, one commit earlier, says the same thing ("a switch after the stop is a Rejected").
- Failure: Enter during or after the stop switches the head to a session that is removed under it, or is refused.
- Fix: keep refusing `stopping`, or keep the session registered until a head leaves it.

### L5. A fold delivery is marked as said when the persist failed
- Commit: `e43f187ed` / `2031c0cdd`
- Where: `crates/harnessd/src/harness/wall.rs:1115`
- What is wrong: `d.stored(&now)` (store `delivered`, room seen mark) runs even when `self.persist()` failed. The warning admits that a restart loses the row.
- Failure: a restart after a failed persist loses the result for good, with nothing left to redeliver it.
- Fix: call `stored` only when the persist succeeded.

### L6. Rolling passes split tool calls from their results at every seam
- Commit: `f277afaaf`
- Where: `crates/turn/src/compaction.rs` `plan_rolling`
- What is wrong: pass boundaries ignore `whole_calls_from`. The providers repair orphans by dropping orphan results and filling unanswered calls, so nothing errors, but the result body at each seam is dropped from both passes' input. The old plan had one seam, and this has N.
- Fix: snap each `to` with `whole_calls_from`.

### L7. A rollback binary leaves a stale `stopped_by`
- Commit: `ccbdc9118`
- What is wrong: a schema-68 binary's `settle_subagent_run` and upsert do not touch `stopped_by`.
- Failure: after a rollback and a roll forward, a row that was resumed and then stopped by a person under the old binary still reads `daemon:close`.
- Fix: none needed beyond a note. The arm comment claims only read-side compatibility.

## Checked and fine
- Schema v69 migration: guarded by the table, additive, and the floor arm is correct. The arm-68 comment was re-indented by rustfmt, which is cosmetic.
- `stop_subagent_run` / `settle_subagent_run` clear and set `stopped_by` consistently. `put_subagent_run` binds `?11` and `?13` correctly.
- `StopBy` word, byte and tag round-trips. An unknown word reads as `Person`, which is the safe default, and the `from_tag` split on `-` is safe because the tags use `_`.
- The shutdown path: `is_stopping` makes `killed` / `settled` / `closed_by_daemon` write nothing, and `"daemon-stopping"` reads as `Person` with no write.
- `resumable` / `recorded_status` for the `killed` causes, and `decide` leaves `killed` rows whatever the cause.
- `vm_reap` writes `daemon:vm-reap` through `stop_subagent_run`.
- `reap_pass::renew_up`: bounded at 32 hops, stops at a non-live parent, and the second loop skips held and parentless owners.
- `JobWatchers.ended_over`: each constructor uses its own `self` set, not the tree's, and the set is cleared on `delivered` and replaced whole at each turn end.
- `delivery::decide`: the `HeldChild` arm comes after `WakeLater`, so an asked reason keeps its word.
- `Hub::take_queued_interrupt`: every caller was updated to the tuple.
- `Slash::ModelsCancel` parses only the two exact words. The child and root cancel doors share `call_off_the_pending_switch`.
- `chosen` / `cancelled` index against the offered list, and the between-turns cancel index is 2.
- `SwitchAsk` lock usage: no guard is held across `sync_pending_row`, so there is no deadlock.
- `task_model` `when` validation refuses an empty or unknown word before anything is queued. `ModelWhen::word` matches `slash::ModelsWhen::of_word`.
- `consent_stands` / `commands_run_unbounded`: the disclosure now follows the substrate. No permission was widened; the `unbounded` computation is unchanged apart from the refactor.
- Launcher `project_of`: `|| true` covers the whole pipeline under `pipefail`, and `--project` is passed only when the key differs.
- `recorded_project` reads the shared index read-only, and only for `Show`.
- TUI `fold_subagents` backfills the title, `prompt_is_state`, the model card's `cancel` shortcut, and `fold_note_clauses`'s relaxed seam test.
- No secrets in the diff. The providers files in tests are fixtures pointing at `127.0.0.1:9`.
