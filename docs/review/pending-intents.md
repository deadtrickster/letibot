# Pending intents: the census

MEASURED 2026-12-01 at `7fd1ab13b` (reading the tree; every line below was read at that sha). The
operator's principle: **every intent a person or a model has issued but the daemon has not yet
carried out is durable** — written to the store when issued, surviving a daemon restart, applied
once, shown again from the store after a restart. This is the census that precedes the one table
(`pending_intent`, the commits after this file): every in-memory pending structure in
`crates/harnessd`, `crates/bridge` and the room modules, what it holds, who issues and consumes it,
what a restart does to it today, and the test that pins that — or `none`.

The defect it started from: `task_message` to a child QUEUED behind the `[subagents]` running cap
is refused (*still starting … a message can only be queued on a session that has opened*,
`crates/harnessd/src/harness/children.rs:3480-3487`), and a message that WAS accepted rides the
child's hub queue, which no restart brings back.

## How to read a row

- **D** — durable today: the store holds it, and a restart reads it back.
- **P** — partly: what it is ABOUT is in the store, but the pending act itself (the delivery, the
  reply, the card) is memory, and a restart rebuilds it from its rows or loses it.
- **N** — not durable: a restart forgets it, and nothing in the store says it was issued.
- **daemon** in the *issued by* column: the structure is the daemon's own bookkeeping (a view, a
  said-once mark, a clock), not a person's or a model's intent. It is listed so the census is
  complete, and the one mechanism does not take it (§ Not covered).

A split store is two files (`docs/store-split.md` § Table assignment): the project file
(`transcript_item`, `todo`, `session_mode`, `queued_prompt`, `subagent_run`, `disclosure`, …) and
`shared.db` (`session`, the queue tables, `project_mode`, `daemon_life`). No transaction spans the
two, which is why several rows below say "two commits".

## A. The hub's command queue — the daemon's one intake

`crates/sessionlog/src/hub.rs`: `struct CommandQueue { q: VecDeque<QueuedCommand>, taken, journal }`
(`:428-434`), the hub's `commands` field (`:685`). Every mutating command a head or the daemon
submits lands here (`Hub::submit` `:2049-2378`, the push at `:2333-2342`; `submit_daemon`
`:2406-2436`). Consumers: the worker (`try_command` `:2617`), the running turn's steering poll
(`try_steering_command` `:2627`), the round-boundary doors (`try_mode_command` `:2690`, …), and a
child's own loop (`take_own_work_until`).

The journal copies ONE kind pair to the store: `CommandQueue::prompts` (`:599-639`) serialises
`Prompt` and `LoadSkill` and nothing else, and `run_journal` (`:448-483`) saves the newest snapshot
to `queued_prompt` (`crates/tokencore/src/store/prompts.rs:9`, v38) on its own thread. So the queue
is two populations.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| A1 | `CommandQueue.q`, `Prompt` + `LoadSkill` (`hub.rs:125-140`, `:216-221`); `taken` (`:432`) holds a prompt taken off the queue until its ROW is stored (`keep_taken` `:570-579`, `stored(held)` `:582-585`, `prompts_stored` `:1053`; the harness's `held_prompts` `harness/turns.rs:4748`) | a prompt or a skill load accepted and not started; one taken and not yet in the transcript | the operator, a bridge (`leticode_send`), a peer → the worker, the steering poll | **D.** `queued_prompt` is read back by `restart::StoreJournal::attach` (`harnessd/src/restart.rs:56-92`) before any restore; an ack that outlived the save says `prompt_not_saved` (`hub.rs:2374-2402`) | `a_queued_prompt_is_journaled_until_taken_and_put_back_by_a_new_hub` (`hub.rs:2947`), `a_blocked_journal_holds_up_neither_the_submit_nor_the_take` (`:3004`), `a_prompt_accepted_during_a_failing_save_is_not_lost_at_close` (`:3069`); `restart.rs:2412` | D |
| A2 | `CommandQueue.q`, `Message { from, text }` (`hub.rs:157-160`) | a parent's live correction to a session: `task_message` (`children.rs:3501-3512`) and the queue's refusal relay (`mergequeue.rs:591`) | the parent's model → the child's steering arm mid-turn (`harness/hub_io.rs:288-298`), its loop between turns (`ChildCommand::Hear` `children.rs:1577-1587`), or the worker's arm (`sessions.rs:4980-5022`) | **N.** Lost. `task_message` already answered *it hears this at its next round boundary* (`children.rs:3539-3545`). See E2 | live only: `a_parked_childs_later_turn_reaches_its_parent` (`tests/a_parked_childs_later_turn.rs`), `a_refusal_is_queued_to_the_live_child_that_wrote_the_branch` (`harness/queue_e2e.rs:1524`); **none** for a restart | N |
| A3 | `CommandQueue.q`, `Mode { name, consented }` (`hub.rs:168-173`) — the `/mode` twin of the pending model switch | a point asked for while a turn runs, applied at its next round boundary (`apply_queued_mode` `harness/turns.rs:3420-3448`); between turns at once (`sessions.rs:5190-5225`) | the operator, a head's card → the round boundary / the worker | **N until applied, D after.** `modes::record` (`harness.rs:894`) writes `session_mode` (project file) and, for a root, `project_mode` (shared) — two commits on a split set; a failed write says `mode_unpersisted` (`:901-908`). The queued command itself is forgotten | `a_mode_set_mid_turn_survives_a_restart` (`harness/tests/store_writes.rs:259`) pins the APPLIED row only — it calls `apply_queued_mode` before the reopen; **none** pins the command across a restart | N |
| A4 | `CommandQueue.q`, `Slash { line }` (`hub.rs:243-245`) | `/queue VERB …`, `/models …`, `/compact`, `/clear`, `/nag`, … | the operator, the bridge → the worker (`sessions.rs:1475-1575` for the queue verbs) | **N.** The verb's effect is durable the moment the worker takes it (§ I); the window is submit → take, and the reply to the author (`slash` / `slash_refused`, a hub warning) never comes if the daemon dies first | `queue_verbs_from_a_head.rs`, `slash.rs`; **none** for the window | N |
| A5 | `CommandQueue.q`, `Compact` (`hub.rs:144`), `Reseat { summarise }` (`:147-151`) | a compaction, a re-seat, asked for and not yet run | the operator → the worker | **N.** Lost; nothing is owed (the fork was never made) | `compact.rs`, `reseat_*.rs`; **none** for a restart | N |
| A6 | `CommandQueue.q`, `AnswerTodo { content, question, answer }` (`hub.rs:276-280`) | the operator's answer to a todo row's question, on its way to the board | the operator → the board (`operator_ask::settle`, `hub_io.rs:302-324`; `children.rs:1523-1547`) | **N until taken, D after** (`todo` table) | `operator_ask.rs`; **none** for the window | N |
| A7 | `CommandQueue.q`, `OperatorShell { line, who }` (`hub.rs:207-213`), `OperatorCall` (`:187-198`), `OperatorResult` (`:200-204`), `OperatorShellResult` (`:224-241`), `Promote` (`:164`), `WithdrawPrompts` (`:255`), `SetOperatorTodos` (`:258-261`), `DriverTodos` (`:263-266`), `ReadJobOutput` (`:248-251`) | the operator's `!` line, an admitted call and its result, a background request, a take-back, the board sent whole, a job's output read | the operator, a driving head → the worker / the round boundary | **N.** The board writes (`SetOperatorTodos`, `DriverTodos`) are durable once applied; the rest is lost. The `!` line's second life is D4 | `operator_shell.rs`, `operator_shell_turn.rs`, `promote_midflight.rs`, `todos.rs`; **none** for a restart | N |
| A8 | `CommandQueue.q`, `Answer { req_id, reply }` (`hub.rs:270-273`) | a card's answer, when no `AnswerSink` is set (with one it is delivered at once, `:2316-2321`, `:2362-2364`) | a person → the asker | **N.** Queued = nobody was waiting; lost | `answers/tests.rs`; **none** for the queue form | N |
| A9 | `CommandQueue.q`, `ModeConfirm { name }` / `ModeConsent { req_id, yes }` (`hub.rs:176-184`) | an unconfined `allow-all` asked for; a person's answer to it | a head, the bridge's `leticode_mode` → `Harness::mode_confirm` (D3) | **N.** See D3 | `child_mode.rs`; **none** across a restart | N |
| A10 | `Inner.handed_on: VecDeque<QueuedCommand>` (`hub.rs:692`, `HANDED_ON_KEPT` `:83`) | the last 64 commands handed to a session's own thread, so a second hand-on is refused | the worker → the thread that owns the session | daemon: a dedup ring over commands that are in the reader's queue; lost with them | `thread_per_session.rs` | — |

## B. The registry's bell

`crates/sessionlog/src/registry.rs:27-50`: `BellInner { pending, opens, wakes, closes }`.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| B1 | `BellInner.opens: VecDeque<String>` (`registry.rs:38`, `ring_open` `:128`) | a session that exists in the registry and has not been opened yet | `leticode_start`, a head's create → the worker's open | **N for the open, D for the row.** `session` (shared) holds the row; a restart opens it only through `--session`/`--continue` or a head's attach | `session_lifecycle.rs`; **none** for the restart | N |
| B2 | `BellInner.pending`, `wakes`, `closes` (`:34`, `:42`, `:45`) | "this session has a command", a wake with no command, a session to close | the daemon → the worker | daemon: notifications; the durable half of each is its own row (a prompt's journal, a settlement's `delivered = 0`) | `registry/tests.rs` | — |

## C. The running turn's steering

`crates/turn/src/steering.rs` and `crates/harnessd/src/harness/hub_io.rs`.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| C1 | `Pending { queued: Vec<SteeringMessage>, urgent }` (`steering.rs:274-279`), fed by `absorb` (`:289-309`), drained by `take_items` (`:346`), returned by `give_back` (`:353`) | messages taken off the source for the next step boundary; an interrupt taken early | the operator's prompt, a parent's `Message`, a notice → the engine's step boundary | **P.** An operator prompt here is journaled as `taken` (A1). A parent's `Message` here is **N** | `steering.rs` tests, `steering_survives_retry.rs` (the give-back) | P |
| C2 | `HubSteering.held: Arc<Mutex<VecDeque<SteeringMessage>>>` (`hub_io.rs:130`; the harness's `handed_back` `harness.rs:371`) | messages a failed or interrupted round handed back, drained before the hub's queue (`hub_io.rs:188-195`) | the round that failed → the next round's poll | **N.** The prompt half is journaled (A1); a parent's message is lost | `steering_survives_retry.rs` | N |
| C3 | `HubSteering.injected: Arc<Mutex<VecDeque<String>>>` (`hub_io.rs:112`; `harness.rs:364`) | the harness's own sentences for the next boundary: intent findings, a stalled round's steer, a restart said without a turn | daemon → the engine | daemon; each is derived from a durable record (`session_monitor` + `monitor_told` `harness.rs:348`) | `stale_told_once.rs` | — |
| C4 | `Harness::gate_admissions: Arc<Mutex<Vec<String>>>` (`harness.rs:315`) | the calls the gate admitted without asking, waiting to be said at a round boundary | daemon → the transcript (`flush_gate_admissions`) | daemon; the corpus row (`adjudication`) is durable, the notice is not | `an-admit-had-no-channel` tests in `crates/tools` | — |

## D. The harness

`crates/harnessd/src/harness.rs` and `harness/models.rs`, `harness/turns.rs`.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| D1 | `Harness::pending_switch: Option<PendingSwitch>` (`harness.rs:488`; `PendingSwitch { choice, model }` `models.rs:39-47`); written by `pend_switch` (`models.rs:570-583`) through `set_provider`'s gate (`:537-558`); taken by `apply_pending_switch` (`:1184-1215`) from `end_turn_clock` (`turns.rs:461-491`, `:489`) | a `/models X` typed while a prompt is in flight, waiting for the turn to end; the session row follows only when applied (`persist_provider_choice` `models.rs:1220-1228`) | the operator (`/models`, the card), a command file → the turn's end | **N.** Forgotten: the open builds `pending_switch: None` (`harness/open.rs:4263`), the session comes back on the model it was on (`restore_provider_choice` `models.rs:1233` reads the row that was never written), and the line is not durable — `model_switch_pending` is `Routine`/`Nothing` (`crates/sessionlog/src/warning.rs:1026`) and `is_durable` (`:1415-1419`) keeps only failures with an act | the live path: `tests/model_switch_at_turn_end.rs` (A mid-turn, D interrupted), `harness/tests/model_switch_cancel.rs`; **none** for a restart | N |
| D2 | the `/mode` twin of D1 | a point asked for while a turn runs | the operator → the round boundary | **N until applied** — this is A3 | A3 | N |
| D3 | `Harness::mode_confirm: Option<PendingModeConfirm>` (`harness.rs:515`, `:572-583`); opened by `ask_mode_confirm` (`:1083-1166`), settled by `answer_mode_confirm` (`:1172-1244`) | an unconfined `allow-all` asked for and nobody has answered; a second ask supersedes it | a head, the bridge's `leticode_mode` (waits `MODE_PATIENCE` `crates/bridge/src/tools.rs:32`, "the daemon keeps the request open past this") → a person's `ModeConsent` | **N.** The card is the hub's view; a restart opens with `mode_confirm: None` and the session stays at its point. Nothing says an ask was open | `ask_mode_confirm_persists_session_row` (`harness/tests/child_mode.rs:407`) pins the APPLIED move; **none** across a restart | N |
| D4 | `Harness::bang: Option<Arc<bangrun::State>>` (`harness.rs:299`) → `bangrun::State { in_flight: AtomicBool, pending: Mutex<VecDeque<(String, String)>> }` (`bangrun.rs:36-43`) | the operator's `!` lines parked behind a run in flight, in submission order | the operator (`OperatorShell`, A7) → the settle arm, one line at a time | **N.** A line typed and never run is never said | `operator_shell.rs`, `operator_shell_turn.rs`; **none** for a restart | N |
| D5 | `Harness::restart_notices: Vec<String>` (`harness.rs:424`), `board_notices` (`:428`), `restart_owed: Vec<String>` (`:431`), `kept_jobs` (`:433`); filled by `restore_after_restart` (`turns.rs:990`), said by `continue_after_restart` (`:844-878`) or as a row (`say_without_a_turn`); the ended jobs are marked delivered only once the notice's row is stored (`restart_owed_stored` `:973-985`) | what the RESTART itself owes the model — the restore's own product, not an intent issued before it | daemon → the next turn | **D.** Every arm is re-read from its rows at every open: `subagent_run`, `job`/`job_context`, `session_monitor`, `todo` (`restart::Owed` `restart.rs:692-712`). A second stop before the notice's row leaves the rows undelivered, so they are read again | `restart_restore.rs` (`a_job_lost_at_restart_is_told_after_a_second_restart` `:1439`, `an_empty_restart_is_said_once_and_starts_no_turn` `:2173`), `harness/tests/restart_notice.rs` | D |
| D6 | `Harness::fallback_continuation: Option<String>` (`harness.rs:494`) | the turn the daemon owes after it moved the session off a model that was out | daemon (the fallback) → the turn's end | **N.** Lost. The session row keeps the model it moved to and the park (`limit_state`), so the next turn is on the right model; the owed continuation is not | `model_switch_at_turn_end.rs` scenario C; **none** for a restart | N |
| D7 | `Harness::limit_park: Option<LimitPark>` (`harness.rs:524`), `limit_saved` (`:537`) | the turn a usage limit stopped, owed again at `until_ms` | daemon (the limit) → the idle pass's `resume_due_limits` | **D.** `session.limit_state` (v56) | `a_restart_after_a_refused_probe_still_owes_the_turn` (`tests/limits.rs:1601`) | D |
| D8 | `Harness::key_wanted: Option<ProviderConfig>` (`harness.rs:462`, set at `turns.rs:3185`, `open.rs:4094`) | a provider chosen whose key does not resolve; the first turn asks for it | the operator's `/models`, the default → the masked secret card | **D for the choice, N for the ask.** The choice is on the session row (`persist_provider_choice` runs on every switch, `models.rs:1193`); the ask is made again | `key_ask.rs` | P |
| D9 | `UsageSaid { said, pending: Vec<String> }` (`harness/usage.rs:277-281`), the harness's `usage_said` (`harness.rs:319`) | usage notices not yet written as rows | daemon → the transcript | daemon; the thresholds said are seeded from the stored notices (`seed`) | `picker_usage_poll.rs` | — |
| D10 | `turn_tools` (`harness.rs:490`), `unsaved` (`:378`), `unsealed_fork` (`:354`), `shadow_held` (`:548`), `turn_monitors` (`:551`), `switch_back` (`:484`) | one turn's own state, alive only while that turn is | the turn → the turn | daemon; a restart's turn is a new one | — | — |
| D11 | `asks_said` (`harness.rs:328`), `nag_choice` (`:332`), `nag_next` (`:341`), `operator_added_at` (`:338`), `stale_told` (`:345`), `monitor_told` (`:348`), `auto_reseat_refused` (`:351`), `gate_told` (`:447`), `workspace_gone_said`, `late_scope_said` | said-once marks and sticky choices | daemon | daemon; the worst a restart does is say a thing twice, and the durable half of each (`session_monitor`, `queue_told`, the transcript) is what re-seeds it | `stale_told_once.rs`, `nag_arms_the_sweep.rs` | — |

## E. Children

`crates/harnessd/src/harness/children.rs` (`TaskSlot` `:129-182`, `HarnessTaskRunner` `:1900`).

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| E1 | the child queue: `TaskSlot { queued: AtomicBool, permit }` (`children.rs:179`, `:177`), `mark_queued` (`:259`), the wait on the child's own thread (`:2711-2725`); the brief itself is `prompt`/`spec` moved into the thread's closure (`:2688-2734`) | a spawn admitted under `[subagents] when_full = "queue"`, waiting for a place; what it will be told | the parent's model (`task`) → the admission, then `run_to_completion` | **D.** `record_start` (`:2581-2627`, called at `:3059` before the thread exists) writes the `subagent_run` row (v26) with `prompt` and `spec_json`, state `running`, owned by this daemon; a restart's `bring_back_recorded` (`:2820`) respawns a row a gone daemon left `running` (`resume` `:3075`). The exception is a row the store refused: "not recorded … a daemon restart will not bring it back" (`:2606-2610`) — `SubagentRecord.pending` (`subagent_record.rs:243`) carries it to the next write | `a_child_running_when_the_daemon_stopped_resumes_and_its_answer_reaches_the_parent` (`restart_restore.rs:367`), `a_queued_spawn_starts_when_a_running_child_finishes` (`harness/tests/childcap.rs:80`); `a_child_whose_record_was_never_written_is_still_listed_and_readable` (`restart_restore.rs:993`) | D |
| E2 | a message to a child: `HarnessTaskRunner::send` (`children.rs:3447-3560`) → `CommandKind::Message` on the child's hub (A2); mid-turn `hub_io.rs:288-298`, between turns `children.rs:1577-1587` / `sessions.rs:4980-5022`; a parked or restart-closed child is reopened first (`:3471-3476`, `reopen_parked` `:2446`, `stored_child_of_mine` `:2520`) | the parent's correction | the parent's model (`task_message`, `crates/tools/src/builtins/task.rs:2522-2618`) → the child's next round boundary or its next turn | **N** once accepted, and **refused** for a child still starting (`:3480-3487`): the parent holds the correction and retries by hand. Nothing pending survives a restart | live only (A2); **none** for a still-starting child or a restart | N |
| E3 | `TaskSlot { again: Mutex<Option<String>>, again_durable, waiting: Mutex<Option<String>> }` (`children.rs:156-164`) | a child's later answer until its record keeps it; the wait a running child is in | the child → the parent's `task_result` | **D** via `subagent_run.later_answer` (v36) and the slot's own `settle`/`settle_later` | `a_later_turn_that_ends_on_its_own_leaves_the_row_settled` (`restart_restore.rs:793`) | D |
| E4 | `TaskJournal { entries, path }` (`harnessd/src/tasks.rs:40-50`) | the dashboard's state file | daemon → `leticode-dash` | daemon: a view, written whole on each record | — | — |

## F. Settlements

`crates/harnessd/src/jobwatch.rs`, `harness/deliveries.rs`.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| F1 | `JobWatchers { undelivered: Mutex<Vec<(BackgroundKind, String)>>, held: Arc<Mutex<Vec<JobCompletion>>>, queue }` (`jobwatch.rs:329`, `:365`, `:203`); the delivery plan's `held` (`deliveries.rs:659`) | a job's or a child's result read by the model but not yet marked; the held batch for the next break | the backend, a child → the model at a boundary or a wake | **D.** `JobRecorder` writes `job.delivered = 0` (v28) and `subagent_run.delivered = 0`; `deliver_settlements_left_undelivered` (`turns.rs:882-959`) re-queues them at every open, and `Owed.settlements` (`restart.rs:695-697`) makes that restart a turn. The mark is written after the row by design (`a_settlement_a_refused_door_never_said_is_still_owed`, `harness/tests/store_writes.rs:292`) | `fork_rearms_settlements.rs`, `child_completion_wakes.rs`, `jobwatch/tests.rs` | D |

## G. Asks

`crates/harnessd/src/answers.rs`, `queue_asks.rs`, `seat_asks.rs`, `operator_ask.rs`;
`crates/sessionlog/src/pending_asks.rs`.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| G1 | `Answers { slots: Mutex<HashMap<String, Slot>>, pattern }` (`answers.rs:46-53`; `Slot::Waiting/Answered/Cancelled` `:33-41`), waited on for `ANSWER_BUDGET` (`:25`, 300 s) | a permission or question card open, the tool thread asleep on it | the model (a call held at the gate) → a person's `Answer` (`hub.rs:2362-2364`) | **N, by design.** The ask dies with the turn: the restart's sweep closes the call as abandoned, the session is owed a turn (`mid_turn`), and an answer to the orphaned card is refused by name (`REJECT_UNKNOWN_DECISION`, `hub.rs:2134-2141`). Nothing is owed after the call is gone | `answers/tests.rs`, `a_restored_session_that_was_mid_turn_is_woken` (`restart_restore.rs:2379`) | N |
| G2 | `PendingAsks { open: BTreeMap<String, Entry> }` (`pending_asks.rs:133-137`), the daemon's relay of cards their own heads cannot answer (`post` `:161`, `deliver` `:219`) | a reviewer's or a child's card, shown on the main session | a session with no head → the main session's heads | **P.** The card is memory; "the boards are the durable half, so a restart posts the cards again" (`queue_asks.rs:3-4`): the ask is a `todo` row with an operator need (`operator_asks`), `req_id` is stable across restarts (`queue_asks.rs:36-48`, `seat_asks.rs` the same shape), and the relay's pass re-posts it | `queue_asks/tests.rs`, `seat_asks/tests.rs`, `room_rowless_ask.rs` | P |
| G3 | `StackOver.answered` (`plugins/conditions.rs:83`) | which layer answered each hook | daemon | daemon | — | — |

## H. Monitors, timers and clocks

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| H1 | `Monitors { inner: Mutex<Registry { live, events }> }` (`crates/tools/src/exec/monitor.rs:633-651`, `:655-660`); a timer's `next` (`:1057-1115`) | a session's monitors — a job's end, a log tail, a command, a plugin condition, a timer | the model (`monitor`) → the poller, the step boundary | **D.** `session_monitor` rows, written by `sync_monitor_records` (`harness.rs:1923`), rearmed by `restore_after_restart` (`restart.rs:1340`; `monitor_rearmed_line` `:972`). A timer's elapsed interval is lost: it is re-armed from now | `monitors_are_rearmed_and_jobs_reminded_and_the_reminder_is_a_turn` (`restart_restore.rs:2468`), `past_the_threshold_monitors_and_jobs_are_only_reminded` (`:2581`) | D |
| H2 | `TodoNagClock` (`sessions.rs:361` `nags`; a child's `ChildTurns.nag`); the pause (`nag_pause.rs`) | the idle plan-check's clock; the operator's pause of it | the board, the operator (`/nag`) → the idle pass | **D.** The clock is re-derived from the board at every open; the pause is `session.nags_paused_until` (v25) and `nags_paused_at` (v51) | `nag_pause.rs`, `nag_arms_the_sweep.rs` | D |
| H3 | `rearm_auto_compact` (`harness/wall.rs:683`) | when the next automatic compaction is due | daemon | **D.** `session.auto_compact_*` (v19) | `compact.rs` | D |

## I. The merge queue's verbs and notices

`crates/harnessd/src/harness/queue.rs`, `mergequeue/`.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| I1 | a queue verb: `/queue RESTART/APPROVE/VETO/RM/RESET/CLEAN/REGATE` (`sessions.rs:1475-1575` → `queue_verb` `harness/queue.rs:41-53` → `mergequeue/verbs.rs`) | the operator's or the model's decision on a row | the operator, the pane's key, the `queue` tool → the row's state, read by `RepoQueue::pass` | **D the moment the worker takes the `Slash` command (A4).** The verb writes `review_queue`/`merge_queue` in its own transaction (`record_transition` `tokencore/src/store/queues.rs:1328`); the serve loop acts on the row. What is **N** is the window before the take and the reply to the author | `queue_verbs_from_a_head.rs`, `mergequeue/tests.rs`; **none** for the window | P |
| I2 | `RepoQueue`'s `rung`, `settings_said`, `seat_said`, `gate: Mutex<Option<InFlight>>`, `fetched`, `proven` (`mergequeue/serve.rs:262-287`), `not_target_said` (`:4982`) | what the queue said once, and a gate run in flight | daemon | **D for the rows, N for the run.** The row stays `gating` and the next pass runs the gate again; the said-once marks are `queue_told` where they must outlive the daemon (`notices.rs`'s `first_time`) | `mergequeue/tests.rs`, `gate_host.rs` | — |
| I3 | the queue's notices to the model (`mergequeue/notices.rs`, `Harness::queue_notices` / `queue_emergency_notices`, `gate_told` `harness.rs:447`) | a red tip, a parked row, a failing step's tail — said once per red tip per daemon | daemon → the model | daemon; de-duplicated on `queue_told` and the session's own set | `queue_census.rs` | — |

## J. A pending reseat

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| J1 | `CommandKind::Reseat` on the hub queue (`hub.rs:147-151`, A5); `auto_reseat_refused` (`harness.rs:351`) | a `/reseat` asked for and not yet run; the last target the automatic reseat refused | the operator, the automatic reseat → the worker | **N.** Lost, and nothing is owed: the fork was never made | `reseat_keeps_measure.rs`, `reseat_tells_the_model.rs`; **none** for a restart | N |

## K. The room

`crates/harnessd/src/room/*` (a session's link), `crates/room/src/*` (the coordinator).

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| K1 | `room::wake::Queues.map: BTreeMap<String, Queue>` (`room/wake.rs:53-62`; `Queue.lines: VecDeque<RoomLine>` `:45`), fed by `push` (`:67`) and `push_chat_in` (`:77`), folded past `HELD_ROOM_MAX` (`:13`) | the room lines waiting in front of a session's next turn: chat, queue events, connection gaps, a restart note | the room's reader thread, the daemon → the held-notices door (`held_quiet` `sessions.rs:368`) | **P.** A chat line is durable in the room's log behind the session's seen mark — "the room retells anything after it on the next join" (`room/link.rs:100-104`; a gap is `note_gap` `:715-725`). A daemon-composed line (a queue event, a gap) is **N** | `room_reminders.rs`, `room_bell_turn.rs`; **none** for a daemon's restart | P |
| K2 | `SessionRoom { beat, room, seen, recent, invited, todo_seen }` (`room/link.rs:24-98`) | presence facts and the pane's snapshot | daemon | daemon; claims and leases live in the room's item store | `room_late_link.rs` | — |
| K3 | the coordinator's `Inner.pending: Mutex<BTreeMap<String, Pending>>` (`room/src/server.rs:213`, `deliver_pending` `:2347`) | chat that arrived while a principal had no connection | the room → the principal's next `hello` | **P.** Memory, but the log keeps every message (chat.rs:1-3) and the principal's cursor is the durable half: a reconnect gets a digest of what it missed | `a_member_reconnecting_after_a_restart_gets_a_digest_of_what_it_missed` (`room/tests/chat.rs:700`), `a_session_reconnects_across_a_restart_on_the_same_listener_and_loses_nothing` (`room/tests/activation.rs:57`) | P |
| K4 | the coordinator's `asked_absent` (`server.rs:232-233`, "Memory only, a restart gives them the grace again"), `dms_awaiting` (`:236`), `consent_asks` (`:238`), `bursts` (`:280-282`, "Memory only"), `gone_since` (`:222-226`) | an ask whose target was away, a dm awaiting its answer, a consent ask, a watch's folded wake, when a session went | the room's principals → the room | **N by the coordinator's own design** (each field's doc says so); the ask and the item themselves are rows in the item store when `with_item_store` was called (`:198-199`; `room/coordinator.rs:203`) | `a_target_gone_past_the_grace_escalates_and_a_reconnect_clears_it` (`room/tests/ask.rs:332`) | N |
| K5 | `room/remind.rs` | the reminder rows the daemon writes into todo boards | daemon | **D**: derived from the room's claims (`held_ms` `:98`) | `room_reminders.rs` | D |

## L. The bridge

`crates/bridge/src/*`.

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| L1 | `push::Outbox { kept: Mutex<Kept { next, cursor, said, pending: VecDeque<Record> }> }` (`push.rs:53-70`) | the notifications a client has not taken | the daemon's events → Claude Code's channel | **D.** "In memory for this run and on disk so a bridge restarted on the same folder resumes" (`:64-65`); `Outbox::at` reads the file back (`:77-78`) | `a_restart_owes_what_it_never_delivered` (`push.rs:1173`), `a_client_that_went_away_keeps_what_it_did_not_take` (`:1137`), `a_restart_says_nothing_it_already_said` (`:1152`) | D |
| L2 | `rooms::RoomLink { pending: Mutex<BTreeMap<u64, Pending>>, delivered, acked, seen, owed }` (`rooms.rs:1166`, `:1161-1176`) | addressed room messages pushed and not yet seen; the cursors | the room → Claude Code (re-raised until seen) | **P.** A bridge is one Claude Code session's process and its memory dies with it; "a fresh process resumes here" from `seen` (`:1178-1183`) and the coordinator's log holds the rows | `rooms.rs` tests | P |
| L3 | `relay::Relay { open: Mutex<BTreeMap<String, Instant>> }` (`relay.rs:40-42`, `BOUND` 30 min `:24`) | Claude Code's own permission prompt ids, relayed to the room | Claude Code → the operator's reply in the room | **N by design**: "The terminal dialog stays open, so a forgotten id is decided there" (`:2-3`) | `relay.rs` tests | N |
| L4 | `Bridge { heads, gone, leased, queue, watching, caller, seat }` (`tools.rs:43-88`) | the sessions the bridge opened and owes a client; `leticode_mode`'s wait on D3 | the bridge's client → the daemon | the sessions are the daemon's (A1 for what is sent to them); `leased` sessions "close with it" | `create_after_close.rs` | — |

## M. The head

| # | structure | holds | issued by → consumed by | a restart today | the test that pins it | |
|---|---|---|---|---|---|---|
| M1 | `App::booting: Option<String>` (`crates/tui/src/app/mod.rs:1263-1266`) | nothing of its own: a prompt typed while the daemon starts is SENT — the socket listens before the worker runs — and journaled like any prompt (A1); the head labels it as running once the daemon has started (`ui/transcript/window.rs:362`) | the operator → the daemon's hub | **D** through A1 | `crates/tui/src/app/tests/` (the boot warnings) | D |

## N. Originated by the daemon (listed for completeness, not intents)

| # | structure | holds | a restart today | the test | |
|---|---|---|---|---|---|
| N1 | `skills_offer::Offers.pending` (`skills_offer.rs:154`), `notes_offer::Offers.pending` (`notes_offer.rs:76`) | an offer the model has not read, counting down to a decline | daemon; the model's acceptance is a `LoadSkill` command (A1); declines are kept per project | `skills_offer.rs` tests | — |
| N2 | `progress::Observer.pending` (`progress.rs:97`), `shadow/*` (`Slot.pending` `shadow/runner.rs:163`, `conversation.pending` `shadow/conversation.rs:116`), `prefill_watch` (`harness/prefill_watch.rs:41`), `plugins/install.rs:42` | a stall's observations, the shadow's request in flight, the prefill probe, an install in progress | daemon; each is the turn's or the daemon's own | their own tests | — |
| N3 | `Court.jobs: msc::Sender<Job>` (`sessions.rs:241`, `:575`) | closures posted to a session's own thread (`ask`, `post`, `finish`) | daemon; the commands they carry come from the hub | `thread_per_session.rs` | — |

## The count

Fifty-five numbered rows, each filed once by what a restart does to its pending act:

- **durable today (12):** A1, D5, D7, E1, E3, F1, H1, H2, H3, K5, L1, M1 — each through its own
  table or file (`queued_prompt`, the restart's source rows, `limit_state`, `subagent_run`,
  `job.delivered`, `session_monitor`, `nags_paused_*`, `auto_compact_*`, the room's claims, the
  outbox file).
- **partly (7):** C1, D8, G2, I1, K1, K3, L2 — the SUBJECT is in the store; the pending act, the
  reply or the card is memory and is rebuilt from the rows, or lost.
- **not durable (20):** A2, A3, A4, A5, A6, A7, A8, A9, B1, C2, D1, D2, D3, D4, D6, E2, G1, J1,
  K4, L3. Three of them are so by their owner's stated design (G1, K4, L3: the asker is gone with
  the thing that asked); D2 is A3 one door over.
- **the daemon's own (16):** A10, B2, C3, C4, D9, D10, D11, E4, G3, I2, I3, K2, L4, N1-N3.

The two that hurt tonight are E2 (a message to a queued or running child) and D1 (a `/models`
typed mid-turn); D2 is the same defect one door over.

## Not covered by the one mechanism, and why

The table `pending_intent` holds what a person or a model issued and the daemon has not carried out.
These doors stay outside it:

1. **Prompts and skill loads (A1, C1's prompt half, M1).** `queued_prompt` is already that table
   for them, with the take-then-store window closed by `taken`/`prompts_stored`. A second table for
   the same job is the second mechanism I36 refuses; `pending_intent` does not hold prompts.
2. **Settlements, the restart's own notices, monitors, the nag pause, auto-compaction, the limit
   park (F1, D5, H1-H3, D7).** Durable through their own rows and re-read at every open. Left as
   they are.
3. **An ask in flight (G1) and Claude Code's relay (L3).** Both die with the thing that asked —
   the turn, or Claude Code's dialog — and an answer to the orphaned card is refused by name.
   Nothing is owed after the caller is gone, so there is nothing to carry across a restart.
4. **The room's and the bridge's cursors (K1, K3, L2).** Their durable half is the room's log
   behind a seen mark; a `pending_intent` row would be a second copy of what the log holds. A
   daemon-composed room line (a queue event, a connection gap) is lost today and stays lost: it is
   the daemon's own sentence, not an intent.
5. **A gate run in flight (I2), a turn's own state (D10), the said-once marks (D11).** A process
   and bookkeeping, not intents; the rows restart the run.
6. **The daemon as recipient.** Nothing today is addressed to the daemon and waits: a queue verb's
   effect is its own row (I1), and a gatekeeper's reseat is a session's (J1). A row for the daemon
   would have to live in `shared.db`, which is a second table in another file; not built.
7. **The window between a verb's submit and the worker's take (A4, I1), and the reply to the
   author.** Covered when the queue-verb family is converted; until then it is the hub queue's
   exposure (A4).

## What the table took

Added as the conversions land, one commit per family. Each *was* is what the sections above
measured at `7fd1ab13b`. The table is `pending_intent` (schema 63, the project file): the recipient,
the kind (a word on disk, so a kind is added without a shape change), the coalesce group, the JSON
payload, who issued it and when, `closed_ms` and `note`. A row **delivered** is `closed_ms` set with
an empty `note`; a row dropped or replaced is closed too, with the note saying which, and is not a
delivery (`Intent::delivered`). The mark is never a second write: `Store::append_items_delivering`
stores a chunk of transcript rows and marks the intents those rows deliver in the SAME transaction.

The three codes the conversions say are rows in `warning.rs`'s `TABLE`, as the census
(`crates/sessionlog/tests/warning_codes.rs`) requires of every code: `task_message_dropped` is
Routine (a stop's own report, beside `subagents_stopped`); `task_message_not_kept` and
`model_switch_not_kept` are failures with a move - the line worked and the durable half did not,
`mode_unpersisted`'s discriminator. Closed rows are never pruned: nothing reads them (the open set
is an indexed read), and the table grows by one row per message or switch.

### Messages (E2, A2, C1's message half, C2) - was N, refused for a child still starting

`task_message` writes a `message` intent the moment it is said (`HarnessTaskRunner::put_message_intent`),
and the message is delivered exactly once, by the door the child's state gives it:

- **A child still starting** (queued for a place, or opening its placement): accepted with the count
  of what waits, and delivered as ONE row after its brief when the child starts
  (`Harness::deliver_what_was_kept`, called in `run_to_completion` before the first turn). Two or
  more are separated by `--- message i of n, HH:MM, from the parent ---`, in the order sent.
- **A running child**: the live path as before (its hub, its next round boundary), with the intent
  riding the command (`CommandKind::Message { intent }`) so the row the engine appends is claimed by
  its words (`HubSteering::claims`) and marked as it is stored.
- **A parked or restart-closed child**: reopened as before; the words row the worker writes claims
  the intent by index (`Harness::words_deliver`).
- **Across a restart**: a child resumed (`resume_run` -> `run_to_completion`) reads what is still
  open after its restart notice. A message the orderly stop carried into the transcript itself
  (`keep_the_words_it_never_read`) is marked by that row's commit, so it is not said twice.
- **A child withdrawn before it starts** (the queued kill, a parent's stop): its intents are closed
  with `dropped: the child was stopped before it started`; the kill's answer and a
  `task_message_dropped` warning on the parent's hub carry the count. The daemon's orderly stop
  drops nothing - the next daemon brings the child back with its messages.

Which rows deliver which intents is `harness::intents::Marks`: by index for the rows the harness
appends itself, by words for the rows the engine appends from steering. `persist_rows` hands the
marks of each chunk to `append_items_delivering` and spends the claims only once the commit landed.

Left as it was: the hub's `Message` queue is still memory - it is the live path; the intent is what
a restart delivers. `submit_a_parents_message` had no caller and bypassed the mark, and is gone.

Tests: `crates/harnessd/tests/pending_intents.rs` (the queued delivery, the withdrawn drop, the
running child unchanged, the mid-turn message once across two reopens, the queued child across a
restart), `harness::intents` (two), `tokencore::store::intents` (three), and
`a_message_to_a_child_still_starting_is_kept_and_the_tool_says_so` in `crates/tools`.

### A pending `/models` (D1) - was N, forgotten by the open

`Harness::pend_switch` writes a `model_switch` intent in the same breath as the field
(`Join::Replace`, group `model`: a later switch is the only one open, and the sentence names the one
it replaced). The payload is the target in `/models`' spelling and the provider WITHOUT its key - a
key is a secret, and the daemon resolves it where the switch is made.

- **Applied at the turn's end** as before (`apply_pending_switch`): the intent is delivered there;
  a switch the apply refuses is closed with `not applied: ...`.
- **Called off** (the model already on chosen while one waits), **replaced between turns** (a
  `/models` after a restart, when nothing is in flight): closed with the note naming what replaced
  it, and the `/models` reply names it.
- **Across a restart**: `Sessions` calls `restore_pending_switch` after `restore_provider_choice`
  (the switch is read against the model the row holds, so a switch to `local` is not mistaken for
  *already on it*). The open `model_switch` row becomes the pending switch again and the
  `model_switch_pending` line is published from the store; `turn_tail::one_turn` applies it at the
  START of the next turn (`apply_a_switch_that_waited`), so that turn runs on the new model, once.

Without a store nothing changes: the field waits in memory as before, and the refusal of the row is
said (`model_switch_not_kept`).

Left alone: **the `/mode` twin (A3, D2)**. A `/mode X` typed mid-turn has no pending state in the
harness at all: it sits on the hub's command queue (`crates/sessionlog`), the round boundary's
`apply_queued_mode` or the worker's arm takes it and writes `session_mode` at once. Closing its
window means journaling `Mode` commands in `CommandQueue` the way prompts are (A1's mechanism, in
sessionlog) - a change outside this branch's crates, and not made. The `mode_switch` kind is in the
table's enum for it and nothing writes it yet.

Tests: `harness::tests::pending_switch` (four: the line drawn from the store and replaced by name,
the next turn on the new model once, a later switch replacing the pending one in the store, and the
restart through `Sessions::open_first` - the door a daemon opens with), `model_switch_cancel` (the
call-off now closes the row).
