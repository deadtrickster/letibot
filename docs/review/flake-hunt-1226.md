# Flake hunt 2026-12-26 (lubuntu2)

Branch `ik/flake-hunt-1226` off `origin/main` `350076bb2`, pushed to origin. One commit per test or
per fixture family; the hygiene work the coordinator added at 03:35 is one commit per crate.

## How it was run

lubuntu2, every run inside `systemd-run --user --scope -q -p MemoryMax=<=96G -p Delegate=yes nice
-n 19`, `CARGO_BUILD_JOBS=24`, checkouts and target dirs under `~` (never `/data`). Debug info was
turned off (`CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`): with it a harnessd target
dir is 150-180 GB, and the root disk went to 100% twice tonight (6.7 GB free at 01:49, 15 GB at
02:51) with other tenants' checks on it. The first build of this hunt died with `ld terminated with
signal 7 [Bus error]` at 6.7 GB free; its target dir was deleted at once. From 02:55 one target dir
of mine at a time (`~/target-flake-fix`, about 30 GB).

Scripts (not in the repo; kept on lubuntu2 in `~/flake-logs/scripts/` beside every run's log in
`~/flake-logs/`):

- `hunt.sh` - `cargo test -p <crate> [--lib|--test=x] -- --test-threads=<t>` in rounds over a list
  of thread counts, one log per run, waits (does not stop) when `/` has under 40 GB free.
- `suite.sh` - every test binary of a package called directly, round after round, so two loops
  never wait on one cargo lock.
- `hammer2.sh` - one test `--exact` n times, beside the package's other binaries or alone.
- `load.sh` - the harnessd lib test binary over and over as load beside a proof run (2 to 4 of them
  at `--test-threads=32`).

Thread counts: default 32 (nproc), 64 and 16.

## Baseline on main

`origin/main` `350076bb2`, lubuntu2, load 10-60: harnessd `--lib` 4 runs (t32, t64, t16, t32), room
4 runs, bridge 3 runs (610-740 s each): no failure. Main fails on this box only under heavier
parallel load, which is what the evidence below is: the coordinator's stack runs on lab1x1/lab1x2
at load ~100, and the proof runs here with 2-4 lib binaries beside them.

The `mainflake` check that was running when the hunt started: its `command_files` binary hung for
over 14 minutes (see 5 below). It was left to finish, as asked.

## Flaky tests found, causes and fixes

Rates are what was observed; most of these fail once in tens of runs and only under load.

1. `late_scope::tests::a_late_answer_is_warned_on_every_live_session` - lab1x2 `s18` once
   (`the live session got the warning`). The test wrote the probe answer with `fs::write`, which
   creates the file before writing it, and `watch` reads the first file it finds: a poll between the
   two reads an empty answer, warns nobody and removes the directory. The launcher already renames
   its answer in. Fix `e2f2f44ce`: the test writes aside and renames, as the launcher does.

2. `harness::tests::childcap::a_raise_admits_the_waiting_in_the_order_they_asked` - lab1x1 and lab1x2
   once each (`["first", "third", "second"]`). A raise to three admitted both waiters at once and
   the order they pushed their names in was the scheduler's. Fix `d9e3db832`: raise by one place, so
   only the queue's head is admitted; a waiter names itself before it frees its place, so the next
   one in is named after it; the first place is freed only after the raise admitted a waiter. My
   first version waited for exactly two names, which a waiter that frees its place at once never
   leaves standing: 0 of 20 alone, caught by the proof loop and corrected before any count below.

3. `harness::tests::child_mode::a_child_of_an_allow_all_parent_runs_exec_without_a_card` - lab1x1
   `s18h` once: `bwrap: Can't find source path /tmp/config-keyed-<pid>/home/.gitconfig`. The
   boundary binds paths under `$HOME`; `config::tests` (`the_box_publishes_which_providers_it_holds_a_key_for`)
   moves `HOME` under `EnvGuard` to a directory it never creates. Fix `42cd2b5d3`: the five
   `a_scope_tree()` tests of `child_mode`, and `a_vouched_move_says_the_confinement_the_substrate_holds`,
   hold `EnvGuard` for their whole run.

4. `bridge` `mode_consent::a_mode_that_needs_nobody_applies_and_allow_all_waits_for_a_person` -
   lab1x2 `s18b` once at load ~100 (`left: "automode", right: "writes allowed"`). The daemon moves a
   session's live point first and writes the session and project rows after it
   (`move_and_record_at`). The test waited for `Settings` to name the new point and read the store
   at once. Fix `e36b4191b`: `rows_reach` polls the store for the row it asserts, under the test's
   own 60 s patience.

5. `harnessd` `tests/command_files.rs` (both tests) - 109 s with lubuntu2's `providers.toml`, 3 s
   with an empty one, and the 14-minute hang in `mainflake`. With no providers file named, the
   session read the box's, and a turn meant to fail on a dead port reached a real model through
   lubuntu2's `127.0.0.1:8888` tunnel. Bisected by config file: `leticode.toml` alone 4 s, the
   providers file is the one (not read, only moved between runs). Fix `d2490b04b`: the fixture
   names its own empty `providers.toml`.

6. `room` `tests/beacon.rs::a_coordinator_that_cannot_send_tells_the_operator_once_and_opens_a_new_socket`
   - lab1x1 once (`never happened: the operator is told the beacon cannot send`); 30 of 30 green on
   lubuntu2 on main. The notice is pushed to the seats connected when it is said, and the operator
   connected after the peer started. Fix `ca96c8201`: `Machine::open_watched` seats the operator
   before the beacon starts. The first version then failed 2 of 30
   (`one outage opens one socket: left 0, right 1`): the notice is due on a clock (`cut_after_ms`)
   and the reopen on a failure count, so on a loaded box the third failure can come after the
   notice. The same commit waits for the reopen; 30 of 30 after.

7. `mergequeue::serve::tests::{one_gate_section_is_the_landing_and_the_targets_health,
   the_full_gate_covers_two_landings_in_one_run, a_red_full_gate_bisects_to_the_second_landing_and_reverts_it}`
   - lubuntu2 at load 120, 3 failures in 2 runs (`` `m-one` never left the queue: Gating ``). `drive`
   gave a row's gate 60 passes 20 ms apart, about 1.2 s, for a gate that runs a real process. Fix
   `a58970498`: poll the row and pass until it leaves the queue, under `SERVE_BUDGET`, the hang
   detector `pass_until` in the same file already uses. This one is a bound change, said plainly:
   the guessed count becomes the file's own hang detector, and the wait still ends on the row.

8. `harness::children::subagent_model_tests::a_cloud_model_resolves_when_the_box_holds_its_key` -
   lubuntu2 proof run once (`no key for deepseek ... in /tmp/config-keyed-<pid>/config/letibot/providers.toml`).
   It asks whether the box holds a key and then resolves, both through `$HOME`/`$XDG_CONFIG_HOME`,
   which `config-keyed` moved between the two reads. Fix `c91e12422`: hold `EnvGuard`.

9. `harness::tests::reviewer_mode::a_reviewer_at_the_operators_allow_all_asks_nothing_at_all` -
   load run once (`bwrap: Can't get type of source /tmp/letibot-own-box-resumed-<pid>/home/.gitconfig`).
   Same class as 3 with an `OwnBox` home. Fix `38491d1ca`: the `a_scope_tree()` copies in
   `reviewer_mode`, `reviewer_guard` and `children` hold `EnvGuard`.

10. `harness::tests::stable_prefix_order::capability_and_box_differences_keep_the_invariant_core_and_core_tools_shared`
    - load run once, same bwrap message with an `OwnBox` home. The one test in its file without an
    `OwnBox`. Fix `acd2cdfb9`: it opens on a box of its own.

11. `harness::tests::reviewer_guard::a_reviewer_whose_guard_does_not_answer_is_refused_and_nobody_is_asked`
    - load run once, bwrap source under another box's `$XDG_CACHE_HOME/letibot/gc/...`. Fix
    `a440ea994`: hold `EnvGuard`.

12. `harness::tests::kept_jobs::*` (four tests) - 8 failures in 72 load runs of the lib on the
    branch before this fix, all `the session opens: Setup(... boundary ...)`. Already fixed on
    `ik/fold-failures` as `6c2ff74eb`; cherry-picked here as `41175eaa7` (same patch, git drops the
    duplicate when that branch lands first).

13. `mergequeue::review::claude_tests::a_re_review_passes_resume_with_the_stored_id` - proof run
    once (`left: "--session-id", right: "cc-1"`). The stub appended its argv one `printf` per
    argument and the test waited for `--resume` to appear, so it could read between `--resume` and
    the id. Fix `db4bd589c`: the stub writes each run's argv aside and renames it in
    (`argv-<pid>.txt`); `recorded` reads every run file.

14. `mergequeue::gate::tests::a_step_is_told_the_base_it_is_compared_against_and_what_changed` -
    load run once (`cat '': No such file or directory`; the log says
    `the gate's changed-path list: /var/tmp/letibot-gate/letibot-gate-sub-10/changed.txt: No such file`).
    A real bug, not only a test one: a run's scratch is `/var/tmp/letibot-gate/<tree>-<run>` with a
    per-PROCESS run number, and a run cleared whatever was at its name. Two lib binaries at once (or
    two daemons gating same-named trees, or nextest's process per test) count the same numbers and
    remove each other's step files mid-step. Fix `a120dae0c`: a name that exists is skipped, never
    cleared; a new test holds a name as "another process" and checks it is untouched.

15. `mergequeue::serve::tests::a_firecode_only_step_is_found_through_its_script` - load run once
    (`None`). `firecode_only_step` joins the project's `[boundary]` with the user's `leticode.toml`
    through `$XDG_CONFIG_HOME` and answers `None` when that load fails. Not proven to be the cause,
    only the one input that moves between runs. Fix `d38c645f4`: hold `EnvGuard`.

16. `harness::open::no_boundary_tests::a_session_with_no_shell_has_its_file_tools_held_to_its_perimeter`
    - load run once (`~/.ssh/id_ed25519` got the generic secret sentence, not `never granted`). The
    test reads `$HOME` for the paths it asserts and `HostBackend::new` reads it again for its fence;
    an `OwnBox` test moved it in between. Fix `9e86a6dde`: hold `EnvGuard`.

17. `harness::tests::kept_jobs::a_restart_keeps_the_job_and_a_plain_stop_kills_it`, again, with the
    `ik/fold-failures` fix in: `bwrap: Can't bind mount /oldroot/dev/null on
    /newroot/tmp/letibot-room-coord-<pid>/room.sock`. `room::coordinator`'s two tests set
    `LETIBOT_ROOM_SOCKET` with a raw `set_var` under a module-local lock, not `EnvGuard`. The
    boundary of a session opening meanwhile lists `$LETIBOT_ROOM_SOCKET` among the box's room files
    and masks it with `/dev/null`; the coordinator test removed the socket before bwrap mounted. Fix
    `c2425e433`: both tests set and put back the variable through `EnvGuard`. The product half is
    open, see below.

18. `room` `tests/chat.rs::an_absent_members_inbox_is_bounded_and_the_ring_still_has_the_rest` -
    2 of 6 room runs on the tip at 04:50 (`the newest 64 are pushed: left 63`). The read stopped at
    the first 200 ms without a push. Fix `6865d1038`: read until the last line sent arrives, under
    the suite's patience. That exposed the second half in the next proof run
    (`in the order they were said`): a real client bug. `Client::on_chat` set the hook and then
    replayed the queued early frames outside the lock, so the reader could hand the hook a newer
    frame while older ones were still being replayed; a reconnected member heard its missed lines
    out of order. Fix `b615a3f47`: the hook goes in only when the queue is empty under the lock;
    frames that arrive during a replay queue for the next round. The bridge installs its hook the
    same way.

19. `harness::tests::seat_inherits::a_reviewer_of_a_live_allow_all_owner_opens_at_its_point_with_no_asks`
    - proof run once, the `OwnBox` home `.gitconfig` again. Fix `966915cad`: both session tests of
    the file hold `EnvGuard`.

20. `room` `tests/peer_marks.rs::a_mark_on_a_crossed_line_reaches_the_other_box_both_ways` - 1 of 25
    room runs (`UnknownAddressee { name: "mac1/s-b1" }`). A live link is not yet a roster: the far
    box's seats arrive after the handshake. Fix `edd5dea85`: this test and the operator-line one wait
    for the far seat in `peer_seats()`, the list the server resolves addressees from.

21. `prefix_cache::tests::every_unknown_cause_is_logged_apart` - load run once (`no best object`
    expected, `http 404 with an empty body` read). The test, `a_door_that_does_not_answer_...` and
    `oracle::tests::a_dead_port` made a refused door by binding port 0 and dropping the listener.
    That port is the next stub server's, in this binary or a parallel one, and a probe of it takes
    the stub's one scripted reply. Fix `dda34e058`: port 1, as `suggest.rs` already does.

22. `harnessd` `tests/dead_endpoint.rs::a_dead_endpoint_moves_to_the_fallback_and_says_so` - the
    integration round on the tip, once (`refused by dead (m 404)`). Same bind-and-drop dead port.
    Fix `aa70c2239`: port 1.

23. `room::link::kinds_tests::an_ordinary_line_still_wakes_the_room_it_is_said_in` - the same
    round, once (`did not wake the room's session: []`). The reader notes the line and then rings the
    bell; the test waited for the note and read the bell at once. Fix `d430b9d24`: wait for both.

24. `mergequeue::gate::tests::a_steps_scratch_is_short_on_a_real_disk_and_gone_when_the_run_ends`
    - `proof10` on the tip, once: the step's printed output carried git's complaint about another
    box's `<home>/.gitconfig`. The step inherits `$HOME`. Fix `d454445d9`: hold `EnvGuard`.

Earlier evidence that is not a flake on main:

- `daemon_reexec::a_replaced_build_is_taken_up_when_idle_and_the_session_keeps_its_exposure_and_mode`
  (`the daemon carries its build record`) and a burst of `mcp::tests::*` /
  `mergequeue::gate::tests::*` failures naming `letibot_harnessd-<hash> (deleted)`: all inside
  minutes where I rebuilt the target dir under a running binary. My artifact, not the tests'.
- `harness::tests::item_pairing::a_round_that_was_cut_and_continued_hands_every_row_its_own_body`
  (lab1x1 `s16g`, a real kimi-code 401 with the fixture's fake key) is fixed on main by
  `b5771d81e` (the door follow moves only the client the file built).
- `harness::tests::head_stable::the_head_is_byte_identical_across_sessions` (lab1x1 `s16a`, `s16d`,
  lab1x2 `claude-children`) changed hash per branch: a head change without a new pin on those
  branches, not a flake. Never failed on main here.

## The class behind 3, 8-12, 15-17, 19 and 24

`EnvGuard` serialises the tests that WRITE `HOME`/`XDG_*`; nothing holds the readers. Any test that
opens a confined session (bwrap binds `$HOME/.gitconfig`, the gc dir under `$XDG_CACHE_HOME`) or
reads the user's config while an `OwnBox` or `config-keyed` test has the environment moved reads
the other test's box, and that box is deleted when its test ends. Each fix above holds the guard in
one more reader. Two more tests in harnessd write the environment with a raw `set_var` and no
`EnvGuard` (`harness/tests/citations.rs` `LETIBOT_GH`, `loglevel.rs` under a lock of its own);
neither failed tonight, both break the same contract. The class is wider than the tests that failed
tonight. Two ways to close it, both bigger than tonight: readers take a shared lock (`EnvGuard` as an `RwLock`, writers exclusive), or
the writers stop moving the process environment and pass the directories to what they test, as
`b5771d81e` did for two tests.

## Hygiene: temp entries (added 03:35)

- `2fa42e1c5` testenv: `TempDir` guard (removed on drop and on a panic, read-only entries made
  writable first) and `remove_tree`; three tests (drop, read-only Go-cache shape, panic).
- `5c1a07e98` `scripts/check-tmp-leaks.sh <crate> [cargo args]`: `cargo test` with TMPDIR at a fresh
  directory of its own, fails naming what is left there and what is new in `/tmp` under this tree's
  prefixes. shellcheck clean, shfmt `-i 2`, portable to macOS (no `find -printf`). Control: fails on
  `letibot-testenv --test env` (the `isolate()` dir), passes on `--test tempdir`.
- `1b9dae3b2` tokencore: every store fixture is a `TempDir` (db files inside one, so `-wal`/`-shm`
  go too). Leak check: main 110 entries per run (`store-migrated-*`, `store-split-*`, `*.db-wal`,
  ...), branch 0.
- `0e467491b` harnessd standing notes: `letibot-standing-*` with its `-notes` sibling in one root;
  the module's tests leave 0.
- `d75d4517c` tools: a short tmux base (`/tmp/letibot-tmux-<hash>`, 62k on lab1x1) now holds
  `.owner` naming the session directory, and the first short base a process makes sweeps every
  `letibot-tmux-*` whose named directory is gone. Bases with no `.owner` (all of today's) are left.
  This bounds the leak, it does not end it: a base is swept by the NEXT process, and a session
  whose directory stays (tests that run under the real `~/.cache/letibot/gc`) keeps its base.
- `6111eab48` room: store, cookie, signal, outbox and peer-marks fixtures are `TempDir`s. Leak check
  40 -> 24 entries per run.

Not done, with the checker's evidence:

- room `dm`, `chat`, `redelivery` (`Scratch` already removes on drop): the coordinator's connection
  threads write `chat.json.state` after the scratch is removed. Needs `Server` to stop and join its
  connection threads on drop; a product change.
- harnessd lib: 337 entries left in TMPDIR plus 81+ `letibot-tmux-*` in `/tmp` per run (local
  run on lab2x1): `shadow-*`, `s-floor-*.db*`, `restart-promise-*`, `switch-cost-*`,
  `letibot-r588-*`, `letibot-commands-ws`, `letibot-roster-cache`, `harnessd-recall-*`,
  `letibot-plugins-*`, ...
- `letibot-launcher-paths-*` (1.3 GB `letibot-multi` copy each), `letibot-disks-*` (read-only Go
  module files), `letibot-work-trash-*`, `lb-sel-cache-*`: not reached tonight. `TempDir` and
  `remove_tree` are the tools; the launcher test wants a symlink instead of a copy.
- testenv's own `isolate()` dir (`letibot-testenv-<pid>`) lives for the process and is never
  removed.

## Bridge: found, not fixed

All under parallel load in the bridge suite on the branch (88 binaries, `--test-threads` 16/32/64),
each green 30 of 30 alone and in 5-15 whole-binary runs:

- `head_api::a_steer_joins_the_running_turn_and_says_so_first` (t16, once): the golden SSE got an
  extra block, `bash ... no tool called bash is available here`. The session seated no `bash`,
  which happens when the cgroup scope tree cannot be made at open; under load the user manager is
  slow. Product question: should a session opened under load lose `bash` silently?
- `head_api::a_follow_completion_ends_at_an_own_card_raised_before_it_attached` (t32, once): the
  follow stream never carried the second card's fence; the held model stream stalled to the 60 s
  endpoint wait instead.
- `permission_relay::an_unknown_id_sends_nothing_and_costs_one_line` (t32, once): `timed out
  waiting` (20 s bound, which of the three waits is not said).
- `no_spin::a_daemon_with_nothing_to_do_does_not_burn_a_core` (t64, once): a CPU budget test at
  load; the gate runs it apart for that reason.

## harnessd: found, not fixed

- `mergequeue::serve::tests::a_gate_past_its_deadline_is_killed_and_timed_out_is_its_own_outcome`
  (load run once on the final tip): the target's health said `TimedOut` but no step carried the
  `TimedOut` outcome. **Fixed 2026-12-27 as R748.** Two clocks started before the gate's own setup
  did - the worker's at `start_gate`, the runner's after the lock - so on a loaded box the worker
  could fire while the runner was still making its scratch, its cgroup or its spawn, and
  `with_deadline` named the run `timed_out` over a step that was `killed`. The steps' budget is now
  armed when the first step's command starts (the local spawn, the host's launch) and the setup has
  its own bound (`GATE_SETUP_DEADLINE`, ten minutes) from when the gate's thread takes the run up,
  after the lock; the worker reads the first from the control the runner arms and the second from
  the gate's watch table. A run the
  worker ends at the setup's bound is unjudged (`Infra`), not `timed_out`. The arithmetic is proved
  on named clocks in `mergequeue::gate::tests::the_deadline_is_armed_at_the_first_steps_command_not_when_the_control_is_made`
  and `mergequeue::serve::tests::the_workers_clock_is_the_steps_budget_from_the_step_and_the_setups_own_before_it`;
  `mergequeue::serve::tests::a_gate_that_never_reaches_its_first_step_is_ended_at_the_setups_bound_and_unjudged`
  covers the setup bound, and the original test now asserts the step's own phase from the pid it
  writes.

- `mergequeue::serve::tests::a_train_whose_target_moved_lands_nothing_and_requeues_every_car`
  (load run once on the final tip, found at 06:55): the target's log ended at `work on two` where
  `work on three` was expected on top. Not looked into.

## Product issues found, not fixed

- A hidden room file is masked per file (`--ro-bind /dev/null <socket>`, `confine.rs`, the
  `hidden`/`room_files()` loop). A coordinator that stops between the listing and bwrap's mount
  makes the session refuse to open. `covered` directories already moved to one `--tmpfs` per
  directory for this reason (the comment above that loop); the hidden room sockets did not. Found
  through 17; on a box it is a `letibot rooms restart` during a session open.
- A session opened while the cgroup scope tree cannot be made seats no `bash` (head_api steer
  failure above). Under load that is a transient, and nothing says it to the session.

## Proof runs

Every proof run is on lubuntu2 with the crate's other tests in parallel: a `--lib` run is all
2,820 lib tests at `--test-threads=32`, and 2-4 more lib binaries ran beside each proof the whole
time as load (`load.sh`). Load average 15-120 over the night.

The final proof, `proof9`, on `b615a3f47` (every fix up to the room client; later commits are
below): 30 consecutive rounds, each of

- `letibot-harnessd --lib`: 30 of 30 green (fixes 1-3, 7-17, 19 and the hygiene commits);
- `letibot-bridge --test mode_consent`: 30 of 30 (fix 4);
- `letibot-harnessd --test command_files`: 30 of 30, 3-4 s each on lubuntu2's real config (fix 5);
- `letibot-room --test beacon`: 30 of 30 (fix 6);
- `letibot-room --test chat`: 30 of 30 (fix 18, both halves).

The load lib runs beside `proof9`: 136 runs, 2 red - `every_unknown_cause_is_logged_apart` (fix 21,
found there) and one `(deleted)` binary artifact of mine.

After `proof9`:

- `peer_marks::a_mark_on_a_crossed_line_reaches_the_other_box_both_ways` (fix 20): 30 of 30 with
  the room's other test binaries running beside each run (`hammer.sh`).
- fixes 21 and 23: `prefix_cache::tests`, `oracle::tests` and `room::link::kinds_tests` together, 30
  of 30 under 4 load lib binaries.
- `proof10` on `d430b9d24`: `--lib` 5 of 6 (the gate scratch test, fix 24), `dead_endpoint` 6 of
  6, 24 load lib runs green beside it.
- `proof11` on the final tip `d454445d9`, stopped at 06:57 for the time limit: `--lib` 11 of 11,
  `dead_endpoint` 11 of 11; 46 load lib runs beside it, 1 red (the train test below).
- fixes 21, 23, 24 and the gate scratch-name change together (`prefix_cache::tests`,
  `oracle::tests`, `room::link::kinds_tests`, the two gate scratch tests): 30 of 30 under 4 load lib
  binaries (the script's summary line still carries the earlier filter's label).

Earlier runs, for the record of how each fix held before the tip moved:

| run | code | `--lib` green | other |
|---|---|---|---|
| proof1 | first fixes | 1 of 6 | childcap v1 red 4 times (my wrong first version), mergequeue `drive` once |
| proof2 | childcap v2 | 0 of 1 | mergequeue `drive` twice: fix 7 |
| proof3 | + fix 7 | 18 of 19 | subagent cloud key: fix 8; mode_consent and command_files 19 of 19 |
| proof4 | + fixes 8-11 | 17 of 18 | claude stub argv: fix 13; mode_consent, command_files 18 of 18 |
| proof5 | + hygiene, kept_jobs | 4 of 4 | stopped for fix 14-15 |
| proof6 | + fixes 14-15 | 8 of 8 | stopped for fix 16-17 |
| proof7 | + fixes 16-17 | 9 of 10 | seat_inherits: fix 19 |
| proof8 | + fix 19, chat v1 | 8 of 8 | chat v1 7 of 8: the client order bug, fix 18 |
| proof9 | tip at `b615a3f47` | 30 of 30 | see above |

Load lib runs beside them, in order: 9 (1 red), 78 (10 red: kept_jobs 8, reviewer and prefix
tests), 20 (3), 40 (2), 47 (4), 36 (0), 136 (2).

Bridge suite (all 88 binaries), on the branch: 5 runs before the room client fix (3 of them red,
the bridge section above), then 12 runs on later tips (4 after the room client fix), all green.
Room suite: 15 runs on fixes 5-7 green, 6 on the tip green, then 6 with `chat` red twice (fix 18), 6 green, 10 with
`peer_marks` once (fix 20). harnessd integration suite (182 binaries): 2 rounds on fixes 5-7
(the second red twice: `daemon_reexec` from my own rebuild, and `kept_jobs` before its fix), 1
round on the tip with fixes 22 and 23 found.

Rounds criterion: the brief's stop rule was two full rounds with no new flaky test. That did not
happen. Every round under the heavier parallel load found one or two more, nearly all of one class
(the environment) or the same shapes (bind-and-drop ports, read-the-other-half-too-early). The hunt
stopped at the time limit, not at the rule.

## Other notes

- `testenv` `silent_skip_lint` fails on main: `crates/letibot/tests/migrate.rs` has two tests that
  print their own skip sentence. Not touched.
- Never edit a running script: `scp` over `~/flake-1226-hunt.sh` while the main hunt ran it.
  Caught before it mattered; later scripts were copied per run.
- `pgrep -f <pattern>` in a kill loop matched its own ssh command and killed it. Known rule, broken
  once tonight.

## Cleanup

lubuntu2: `~/target-flake-fix`, `~/target-flake-1226` and both checkouts deleted; logs and scripts
kept in `~/flake-logs` (35 MB). lab2x1: `/build/target-flake-1226` and both worktrees removed. The
temp entries my own runs left in lubuntu2's `/tmp` (the leak this record is partly about) were not
removed: nothing tells mine from another tenant's but the prefix.
