# Review 1 - letibot `ff1138f9e~1..0c7278038` (45 commits)

Read-only. Diffs read with `git show`, surrounding code read at `0c7278038` (HEAD of range; line numbers are HEAD-of-repo unless said). No build or test run.

Commits read in depth: a641a4c7c, 3bdac72da, 5fc78db73, b3e51c675, 0c7278038, d06c2f266, b273c8beb, 3eda316eb, 7e255e3ef, 077a8d16a, 81dcaa1d9, 09adf3284, 14b4f30a9, f71d2b73f, 689227a7f, 977157427, f3dffbba7, 1bbdd3067, ec8000a8a, ea01ad0fe, 36b266d72, 938ba6694 (room server part), 5587fe015, 585597713, 6c6250960, dd9c4dad5, 01e14f873, 2c71f6cd7, 10a53c558, e76715585.
Skimmed only (UI/transcript rendering, messages): a1831fac9, 0d5c5c474, 82fef3c55, 5d1ea4df2, 1b4fac131, ae6866a25, 6a961d75f, 8bd6f6a6a, ff1138f9e, bf6918404, 1a00139db, cb071414c, 0768eb524, a26c84f54.

---

## F1 - HIGH - 077a8d16a - a running place taken for `task_message` leaks when the delivery then fails

`crates/harnessd/src/harness/children.rs:5070-5150` (`task_message` send path), `place_for_a_message` (added in 077a8d16a), `deliver_what_waited`.

`place_for_a_message` takes a permit from `Admission` and `slot.hold(permit)`s it BEFORE the child is reopened or the message is submitted. Every failure after that returns `Err` with the permit still held on the slot:

- `reopen_parked(handle)?` (line 5078) - fails when the store has no resumable row or `create_under` errors;
- `hub` is `None` (5081) - reachable when the slot exists, the child is not live, not parked and not a stored child;
- `hub.submit` answers anything but `Accepted` (5148);
- `!hub.wake_its_own_reader()` (5114).

The same in the queued path: `say_it_when_a_place_frees` does `slot.hold(permit)` and then `deliver_what_waited`, whose three failure arms (`reopen_parked` Err, no hub, submit refused) return without releasing it.

No turn runs, so `settle_with` never drops the permit; it lives until the slot is dropped (tree lifetime) or a later `hold` replaces it. Also, when `slot` is `None`, `slot_to_hold_a_place` pushes a brand-new `TaskSlot` for the handle into the tree's table, so the leaked place is held by a slot nothing else ever settles or kills.

Failure scenario: `[subagents] max_running = 2`, `when_full = queue`. The model sends `task_message` to a parked child whose store row was archived. `place_for_a_message` takes place 1 of 2, `reopen_parked` errs "the store has no row for it now". Repeat once more and the tree has 0 free places with nothing running: every later `task` spawn waits in `admit_or_wait` until the daemon restarts.

Fix: take the permit into a local guard and `hold` it only after the delivery is `Accepted` (or drop it on every `Err` arm); in `deliver_what_waited` release (`slot.release()` / drop the permit) on each failure arm. Remove a slot created by `slot_to_hold_a_place` when the delivery fails.

## F2 - MEDIUM - 977157427 - `?` in a block exits the whole `resolve_waits` closure, so a job wait with no `updated_ms` is never freed

`crates/harnessd/src/harness/nags.rs:268-272`

```rust
let at = {
    let store = self.store.as_ref()?;
    let ms = store.job_updated_ms(&self.cfg.session_id, handle).ok()??;
    Some(super::open::seated_at(ms as i64))
};
```

Before the commit this was inside `state.as_ref().and_then(|_| { ... })`, so `?` only made `at` `None`. Now it is a plain block, and a block is not a try scope: `?` returns `None` from the `|need| match need { ... }` closure, i.e. "the condition is not met". The commit's intent is that an `Ended`/`Lost` fate frees the wait and `at` is only decoration.

Failure scenario: any of a session with no store (`self.store == None`), a store read error, or a job row whose `updated_ms` is NULL (`job_updated_ms` -> `Ok(None)`), or a job that ended in the live table (`fate_of` returns `Ended` from `live`) before its row was written. The row's `wait_on: job` stays waiting for ever; the nag keeps nagging over a job that ended. Tests always have a store with a written row, so they cannot see it.

Fix: `let at = (|| { ... })();` or `self.store.as_ref().and_then(|s| s.job_updated_ms(..).ok().flatten()).map(|ms| seated_at(ms as i64))`.

## F3 - MEDIUM - a641a4c7c - the child's consent gate uses `Voice::is_operator`, which admits non-person heads and `letibot-browser`

`crates/harnessd/src/harness/children.rs:1072` (`K::ModeConsent { .. } if voice.is_operator()`), `crates/harnessd/src/harness/turns.rs:323-347`.

The commit says "only a person consents" and "`letibot-mcp`, `agent:<who>` and the harness's own fall to the refusal". `Voice::of_command` makes every command whose identity is not `is_agent_identity` (empty, `letibot-mcp`, `agent:*`) a `Voice::Operator(kind)`. Voice's own doc says "A seat's program types as the operator on the socket", and `Voice::a_person_typed` exists exactly to separate a `tui`/`acp` head from a program on a `remote`/`editor` head. `is_operator` does not.

Concretely, `nag_pause.rs:38` classifies identity `letibot-browser` as `NagBy::Bridge` (a program) and `/subagents` refuses it, but `is_agent_identity("letibot-browser")` is false, so for the child consent door it is `Voice::Operator` and its `ModeConsent` reaches `answer_mode_confirm`.

Failure scenario: a program connected as a `remote` head with an identity other than `letibot-mcp` (or `letibot-browser`) answers a parked child's `allow-all` card `yes`; the child widens to the consented point with no person involved.

Fix: gate on `voice.a_person_typed()` (or a shared `is_program_identity` used by both `NagBy::from_identity` and `is_agent_identity`), and add `letibot-browser` to whichever list is chosen so the two gates agree. Test with a `remote` head and with `letibot-browser`.

## F4 - MEDIUM - 3bdac72da / 5fc78db73 - `stored_point` reads a child's `inherited` row as a narrowing for its descendants

`crates/harnessd/src/harness/open.rs:481-527` (`stored_point`), `open.rs:777-789` (the new guard), `open.rs:3586-3632` (the new `record_inherited` write).

3bdac72da now writes a row for every child at open, marked `inherited`/`inherited-clamped`, and the commit says "the next open reads a row marked inherited as nothing, so a seat's clamp can never become the child's own word and a parent that narrows still narrows it". The guard is only applied to the session's OWN row (line 777). `stored_point` walks the parent chain with `own(id)` = `store.session(id)` for every intermediate session and takes any row `no_wider_than(point)` - it never asks `point_from`.

Failure scenario: root R at `writes-allowed` spawns child C (C's row: `writes-allowed`, `inherited`). The operator moves R to `allow-all` with a yes; C widens live through `widen_to_parent` (which writes no row). Daemon restarts; C's grandchild G is resumed (or C spawns after R is closed). `stored_point(store, reg, C, ...)` starts at R's `ALLOW_ALL_HERE`, then C's stale `writes-allowed` row is no wider, so G opens at `writes-allowed` with `exec: Ask` - the exact "children of an allow-all parent raise cards" symptom the commit fixes, one level down. The same happens with an `inherited-clamped` row: C's seat clamp becomes G's ceiling even when G's seat could carry the point.

Fix: in `stored_point`'s `own` closure, skip rows whose `point_from` `was_inherited`. Add a grandchild test that widens the root after the child's open and restores.

Also minor in the same hunk: for a child with its own narrower row (`POINT_OWN`), `record_inherited` rewrites `consented_at` with the parent's instant (or `None`), overwriting whatever the child's own row carried.

## F5 - MEDIUM - f71d2b73f - a restart that times out leaves a pending SIGTERM, so the daemon later stops with no replacement

`scripts/letibot`, `restart_heard()` (added in this commit).

`restart_heard` sends SIGTERM first, then waits `HEARD_TENTHS` (10 x 0.5 s = 5 s) for the marker to vanish. On timeout it removes the marker, says "it was NOT stopped ... Nothing was interrupted", and exits 1. A signal cannot be recalled. If the daemon only was slow to take it (signal thread delayed on a loaded box, or a mask that is later lifted), it processes SIGTERM after the launcher gave up - now without the marker - and does a plain `--stop`: turns interrupted, jobs ended as a stop ends them, and nobody starts a new daemon. That is exactly the "a turn spent on a daemon that is then never replaced" outcome the commit calls worse than a refusal.

Failure scenario: lab2x1 at load average above core count; `letibot --restart`; the daemon's handler runs at 6 s; the launcher already printed "NOT stopped" and exited; the daemon exits a few seconds later and the folder has no daemon.

Fix: either do not remove the marker on timeout (so a late take is still a restart, and a launcher re-run can finish the start), or follow the timeout with an explicit "the signal is pending - if it is taken later this daemon will restart/stop" and keep waiting for the pid while the marker exists. Also consider checking `SigBlk` in `/proc/<pid>/status` before signalling, which detects the inherited-mask case without sending anything.

## F6 - LOW - b273c8beb - `job_kill` can publish `stopping` after the thread's terminal `failed`, so the row hangs on `stopping`

`crates/harnessd/src/harness/children.rs`, `publish_stopping` (the `say_stopping_row(); if slot.has_exited() {...} else publish(stopping)` sequence) and `end_the_childs_thread` -> `say_a_stopped_childs_ending`.

Order on the kill thread: set the bit, test `has_exited()`, publish `stopping`. Order on the child thread: `end_the_childs_thread` (takes the bit, publishes `failed`), then `mark_exited`. Interleaving: kill sets bit; child takes bit and publishes `failed`; kill reads `has_exited() == false` (not marked yet); kill publishes `stopping`. The last event on the row is `stopping`, and the bit has been spent, so nothing answers it - the defect this commit fixes, in a narrower window.

Fix: after publishing `stopping`, re-check `slot.has_exited()` and if so call `say_a_stopped_childs_ending` again (the bit-take keeps it once-only only if the bit is set again before the publish); or publish `stopping` under the same lock/sequence the exit path uses.

## F7 - LOW - 09adf3284 - `made_real` moves a covered dir's `kept` entry (and grants) out of the dir when the entry is a symlink

`crates/tools/src/exec/confine.rs`, `prepared()` loop over `view.covered[].kept` and `view.grants`.

`made_real` canonicalises the WHOLE path including the last component. A `Cover::kept` entry exists to keep a name visible inside an otherwise empty tmpfs. If that name is itself a symlink (an agent socket linked from `/run/user/<uid>/...` or `~/.ssh/agent.sock` -> `/tmp/ssh-XXX/agent.N`), the entry becomes the target path, which is bound outside the covered dir; inside the view the covered dir no longer has the name, so `connect($SSH_AUTH_SOCK)` fails with ENOENT. Same for a home grant whose last component is a symlink (`~/.cargo` -> `/data/cargo`): the bind moves to `/data/cargo` and the `~/.cargo` name is absent in a non-wide view. The commit's test only covers a mask whose PARENT is a link.

Fix: canonicalise the parent and re-join the final component (`made_real(parent).join(file_name)`), which still fixes the "mkdir parents under a link" failure the commit is about, and keeps the name the program uses.

## F8 - LOW - 5587fe015 - an aborted Anthropic round leaves its POST and body-reader threads holding the connection

`crates/provider/src/beat.rs` (`off_thread`, `lines_off_thread`), used by `anthropic.rs` from this commit.

On `Stop`, `off_thread` returns `Aborted` and leaves the POST thread running; `lines_off_thread`'s thread blocks in `read` until the next line. Before this commit the reader was dropped on the round's own thread, which closed the socket and let a server cancel generation. Now a silent door (the case the commit targets: a door holding the request for a slot) keeps the request, the socket and the server slot until it answers. Each interrupt adds one more.

Failure scenario: a local Messages-protocol door (llama-server via its Anthropic endpoint, or a proxy) with one slot; the operator presses Esc during a long prefill, re-asks; the new request queues behind the abandoned one, and the "deafness" the commit fixes becomes a queue. Openai had the same shape already.

Fix: hold the response/`Agent` behind something the caller can close on abort (e.g. keep the `ureq` call's socket via a timeout config or `Agent` with `timeout_recv_body`, or shut down the TCP stream on abort); at least note it in the TODO row next to the gemini/responses gap.

## F9 - LOW - 977157427 - a wait on a job with no row is never freed now

`crates/harnessd/src/harness/nags.rs:266` (`JobFate::Unknown => return None`), `crates/harnessd/src/harness/job_window.rs`.

Before, `Unknown` met the condition ("a handle this daemon never heard of is what that looks like after a restart"). Now it never frees. A row that waits on a mistyped handle, a job whose row was pruned, or a job from before the store split (row in another project file - see 1bbdd3067) waits for ever with no sentence. `fate_line` still says "its result is unavailable", so the due notice and the sweep disagree about whether the condition is met.

Fix: free `Unknown` after a grace (as `graced` does for endings) with the "no such job here" sentence, or refuse the wait at `todo_write` time when the handle is unknown.

## F10 - LOW - 81dcaa1d9 - tree copy for a VM now has a hard 30-minute kill

`crates/tools/src/firecode.rs`, `COPY_BOUND = 1800 s` in `copy_tree`.

`rsync_cmd(..).output()` had no deadline; the commit added `run_command_until(.., COPY_BOUND, stop)`. The commit message frames the poll as stop-ability only, but it also kills a copy that is merely slow (5 GiB on a spinning `/data`, or a box under the nice-19 build load) and fails the placement with "did not finish within 1800 s". Not in the commit message or the TODO row.

Fix: pass `Duration::MAX` (stop-only), or make the bound configurable and say it in the R519 row.

## F11 - LOW - 3eda316eb - `/subagents` on a child writes the child's row but moves the root's tree cap; a restart restores something else

`crates/harnessd/src/harness/subagent_cap.rs` (`subagents_cap_verb`), `Admission::open_tree`.

`set_subagent_cap(&self.cfg.session_id, cap)` writes the row of whichever session ran the verb, while `set_cap(self.cap_tree(), cap)` moves the whole tree's cap. Run from a child, the root's row is unchanged; after a restart `open_tree(fresh=true, root_row)` restores the root's value, and the child's row is applied only if/when the child reopens (`fresh=false`, "sets only what the row says"), overriding the root's. `/subagents default` on the child clears the live cap but the root's stored row brings the old one back. Also `caps` entries keyed by a pointer address are never removed when a tree dies, only when a fresh tree lands on the same address.

Fix: write the tree root's row (`registry` root of `self.cfg.session_id`), and remove `caps[tree]` when the tree's last slot table is dropped.

## F12 - LOW - 2c71f6cd7 - fixture re-baselined to the product, and still timing-bound

`crates/harnessd/tests/model_switch_when.rs:866-909`

The red was resolved by changing `here.count()` 1 -> 2: "at the next round" now means the round after the one in flight when the card is answered, so the operator pays an extra round on the old door. The commit documents this as a deliberate R500 consequence; flagging only because the assertion now encodes a UX regression as correct. The scenario also depends on the answer landing inside a 6 s streaming window (`TICKS = 40` x 150 ms); on a loaded gate box `here.count()` becomes 3 and the test goes red for timing, not behaviour.

Fix: drive the card answer off an event (the card being posed) rather than the tick window; keep a TODO for posing the card mid-stream.

## F13 - LOW - 1bbdd3067 - a NEW session's project file now follows `--workspace`, not the process cwd

`crates/harnessd/src/config.rs` (`for_the_daemon` sets `store_key = None`), `cli.rs::follow_the_session`.

`follow_the_session` handles a RESUME by session id. For a non-resume start whose cwd differs from `--workspace` (the bridge case the commit names), the daemon now opens `projects/<hash(workspace)>.db` where it previously opened `projects/<hash(cwd)>.db`. Project-scoped rows written before (project `mode` row and its consent, job rows, todo boards of sessions started there) stay in the old file and are invisible to new sessions in that folder; a project `allow-all` set before the deploy silently reverts to the default point. Not mentioned in the commit or docs.

Fix: one-time note/migration, or have `follow_the_session` also fall back to the cwd key when the workspace key's file does not exist.

---

## Checked and fine

- d06c2f266 `leticode_model` through `head_or_child`: same door and patience as `leticode_mode`; no new privilege.
- a641a4c7c route half: the four mode kinds added to `give_back_to_its_own_reader` and the four `hand_back_to_the_owner` calls are consistent with `/clear`.
- 0c7278038 consent sentence now reads `backend.boundary()`; matches `commands_run_unbounded` at open.
- 3bdac72da `on_this_box` substitution: consistent with "allow-all = no sandbox" policy and `mode_needs_consent` now asks on confined boxes too (stricter, correct).
- b3e51c675 schema 68: additive column guarded by table+column probe; `READER_ARMS` entry present; `set_session_mode` clears the mark on a choice.
- 7e255e3ef slot-size cap 704 -> 768: test-only, census documented.
- 3eda316eb admission FIFO: ticket removed on `given_up`, `notify_all` after take; `/subagents` refuses `NagBy` non-operator; cap written to store before the live move.
- 14b4f30a9 bundle reaper: `is_repo` before `host_read`, retry backoff clamped, scratch under `[gc] root`, `.home` compare guarded by non-empty heads; path parsed last so spaces survive.
- 6c6250960 `NEED_KINDS` single list: parser allowlist, schema enum and refusal all derive from it; entry-level schema drops `required` only on the clone.
- 36b266d72 `todo_read`: `Access::Read`, shares the one `Arc<TodoBoard>`, writes nothing.
- 938ba6694 subtree room: domain-separated key, `Members` no longer creates rooms, `end_if_empty` excludes wide seats and requires empty members and items.
- ec8000a8a unreadable session-mode row is said instead of silently falling to `--mode`.
- 585597713 prompt pin: `speak()` keeps `prefix`, `base_system`, `cfg.system` together; auto-reseat still gated by the masked fingerprints.
- 01e14f873 `/reseat` uses `reingest_riding(false)`; wake still rings only when something rode.
- dd9c4dad5 `strip_the_shell` keeps job verbs; they are `Access::Exec` so the gate is still consulted.
- ea01ad0fe `nearest_model` suggestion only on refusal; brief-path scan reports, does not widen the view.
- f3dffbba7 later-turn `running`/ending brackets only on `Prompt|Message`; terminal word clears the stopping bit.
- 689227a7f `resolve_ended_waits` at the wake door: idempotent sweep, no new state.
- 81dcaa1d9 stop plumbing: `without_stop()` after placement so teardown is never refused; `discard` defaults to `close`.
- 10a53c558 / e76715585 fixtures: windows derived from the measured prefix, monitor allow rule scoped to `monitor`; assertions kept.
