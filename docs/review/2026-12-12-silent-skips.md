# Silent skips: tests that pass because the apparatus was not there

2026-12-12, R524. Base `a26c84f54` (`main`), worktree `wt/silent-skip-audit`.

A test that returns early when something is missing runs nothing and reports **ok**. The suite
stays green on a box that never had the thing under test, and nobody learns. R520 found thirteen
`letibot-harnessd` reds hidden by one shape of it (`let Some(_) = vocab_gguf() else { return; }`
under `--features local`); R516 found the other half (a fixture that waited out a missing model
server instead of skipping). This is the audit of the whole workspace, the one door every such
test now goes through, and the lint that keeps a new one out.

## What was measured

| | |
|---|---|
| `.rs` files walked under `crates/` | 1 750 |
| `#[test]` / `#[tokio::test]` functions | 11 680 attribute lines |
| test functions that SKIP on something | **623** |
| `#[ignore]`d tests (never run, so never a silent pass) | 69 |
| files exempted from the lint, with a reason | 5 |

A skip is counted once per test function, at the first of: a `let Some(..) = … else { return }` /
`if … { return }`, or a printed skip sentence. 623 test functions across 14 crates can return
early. **Before this change, 30 of them answered without reaching the door - 3 with no line at all
and 27 with a sentence `LETIBOT_REQUIRE_APPARATUS` did not act on.** The other 593 already went
through the helper - `letibot_tokencore::apparatus` - or through a fixture that does. Fifteen more
reached the door and then printed a second sentence of their own; the duplicate is gone.

## The one door

`crates/tokencore/src/apparatus.rs` (unchanged in shape; three functions added):

| function | says | refusable |
|---|---|---|
| `present(what, here)` | "SKIPPED: {what} is not on this machine" and answers `None` | yes - `LETIBOT_REQUIRE_APPARATUS=1` panics |
| `absent(what)` | the same, for a caller that already knows | yes |
| `applies(what, on_this_platform)` | "NOT APPLICABLE on {os}" | **no**, on purpose: no box can fix a platform |
| `probe(what, addr)` (new) | a 400 ms TCP connect; absent, skip-or-fail | yes |
| `answers(addr)` (new) | the connect alone, silently, for a caller with its own sentence | - |
| `model_required()` (new) | `LETIBOT_REQUIRE_APPARATUS` OR `LETIBOT_REQUIRE_MODEL` | - |
| `refusal_note(what)` (new) | appends to `LETIBOT_APPARATUS_REFUSALS`, the file a gate step reads | - |

Two mechanism changes ride on it:

- **`letibot_turn::serving::skip_live_test`** now honours `LETIBOT_REQUIRE_APPARATUS` as well as
  `LETIBOT_REQUIRE_MODEL`. A model server is apparatus, and the gate sets the apparatus variable;
  before this, a gate that demanded apparatus accepted a suite in which every live test skipped.
- **`serving::reachable`** takes a short TCP connect before it asks `/props`. An address that is
  black-holed read as a request that never came back - the shape R516 spent 80 minutes on - and
  now reads as absent in under half a second.

## Table 1 - the skips this change routed

Each row was a hand-written early return (or a printed sentence) that no run could refuse.

| test | crate | what is missing | behaviour before | refusable now |
|---|---|---|---|---|
| `the_heap_plateaus_at_what_the_sessions_hold` | harnessd | `/proc/self/status` (the `RssShmem` half) | passed, one verdict silently unmeasured | **yes** |
| `a_dead_command_monitor_is_not_said_rearmed` | harnessd | a process host, so the session seats a `monitor` | printed `skipped:`, passed | **yes** |
| `a_monitor_that_ended_before_a_restart_is_not_restored` | harnessd | the same | printed, passed | **yes** |
| `a_daemon_that_panics_at_its_start_leaves_the_cause_on_its_record` | harnessd | the debug-only start-record panic seam | printed, passed | **yes** |
| `a_transcript_from_the_other_dialect_re_renders_under_this_one` | harnessd | the real store and the vocabulary, when `LETIBOT_CHECK_REAL_STORE=1` | printed, passed | **yes** |
| `a_test_never_reaches_the_real_landing_root` | harnessd | a data directory | **silent** return, passed | **yes** |
| `the_real_synced_claude_skills_are_not_offered_to_a_plain_seat` | harnessd | `$HOME/.claude/skills/synced` | printed, passed | **yes** |
| `an_unrelated_subject_is_not_offered_under_the_real_tier` | harnessd | the built-in MiniLM checkpoint | **silent** `None`, passed | **yes** |
| `a_cloud_model_resolves_when_the_box_holds_its_key` | harnessd | a deepseek key | printed, passed | **yes** |
| `the_local_model_answers_in_the_schema` | harnessd | a model server on `127.0.0.1:8080` | printed, passed | **yes** |
| `a_confined_pane_sees_only_its_view_and_keeps_its_terminal` | tools | a usable bwrap boundary | printed, passed | **yes** |
| `this_boxs_real_firecode_cache_is_walked` | tools | a firecode cache | **silent** return, then a print | **yes** |
| `an_archive_step_that_fails_leaves_the_tree_and_marks_the_holding_stuck` | tools | an unprivileged uid (root ignores the mode bits) | printed, passed | **yes** |
| `a_shared_target_over_its_quota_goes_only_under_a_free_lock` | tools | an exclusive `flock` | printed, passed | **yes** |
| `a_four_this_box_has_is_never_passed_over_for_a_three` | tools | a bash 4+ on the box | printed, half unmeasured | **yes** |
| `a_tools_own_tighter_cap_still_wins` | tools | a process host | printed, passed | **yes** |
| `three_configurations_of_one_unit_leave_keep` | tools | a `cargo` this box can run | printed, passed | **yes** |
| `a_cargo_home_that_the_host_cannot_write_is_skipped` | tools | an unprivileged uid | printed, passed | **yes** |
| `a_local_page_renders_to_a_png_of_the_requested_size_and_dom_gives_its_text` | tools | Chrome/Chromium and `LETIBOT_TEST_CHROME=1` | printed, passed | **yes** |
| `a_page_served_by_a_session_job_renders` | tools | the same | printed, passed | **yes** |
| `a_sandboxed_stdio_server_cannot_write_outside_its_view` | mcp | a measurable bwrap boundary | printed, passed | **yes** |
| `a_sandboxed_server_outlives_the_thread_that_started_it` | mcp | the same | printed, passed | **yes** |
| `every_session_in_the_real_store_restores_with_its_chain_intact` | turn | a session store, when the real one is opted into | printed, passed | **yes** |
| `a_row_whose_tokens_were_changed_is_refused_by_name` | turn | the same | printed, passed | **yes** |
| `rows_and_items_that_do_not_pair_are_refused_rather_than_zipped` | turn | the same | printed, passed | **yes** |
| `the_fabric_block_reads_live_then_serves_the_cache_labelled_stale` | flowy | a live flowy node (`FLOWY_LIVE=1`) | printed, passed, **and was not `#[ignore]`d** | **yes** |
| `the_real_node_answers_nag_with_the_fields_this_struct_names` | flowy | the same | printed, passed, **and was not `#[ignore]`d** | **yes** |
| `the_usual_path_reaches_the_node_or_is_refused_by_the_holder` | flowy | the same | printed, passed | **yes** |
| `the_node_client_reads_whoami_readers_and_a_room` | flowy | the same | printed, passed | **yes** |
| `the_fabric_shelf_lists_and_loads_a_skill` | flowy | the same | printed, passed | **yes** |

Fourteen `letibot-turn` tests (`engine_decisions.rs`) and `template_refusal::skip_without_apparatus`
already went through `present_gguf()` and then printed a second skip sentence of their own; the
duplicate line is gone, and the door's own sentence - which is the refusable one - is what a reader
sees. The same duplication is not present in the `#[ignore]`d live targets (`compact_live`,
`todos_live`, `sudo_ask_live`, `term_pane_live`), which keep their `#[ignore]` and their door.

## Table 2 - what still skips, and why the lint allows it

| file | tests | why it is not the helper's |
|---|---|---|
| `crates/room/src/peer/announce.rs` | 1 | a multicast loopback is the NETWORK's, not apparatus. The `room` crate holds no `tokencore` on purpose (`Cargo.toml` says so), and each skip names its own socket error. |
| `crates/tokencore/tests/default_store_guard.rs` | 1 | the test binary re-executes ITSELF on an inherited variable; a missing variable means this is the parent half, not missing apparatus. |
| `crates/bridge/src/titles.rs` | 1 | the process's own start time, which is the fact under test. |
| `crates/embeddings/src/wordfreq.rs` | 1 | a fixture's own input. |
| `crates/tui/tests/stop_force.rs` | 1 | a fixture daemon re-exec, keyed on its own variable. |

`#[ignore]` is allowed everywhere and is not counted above: an ignored test never runs, so it
cannot pass by accident, and `cargo test -- --list` shows it as ignored. 69 tests carry it - the
live `llama.cpp`, sudo, terminal, firecode, Kimi, flowy, Brave and OpenCode targets, plus the
measurements (`footprint_plateau`'s brief scale, `similarity_measure`, `embed_latency`,
`r66_daemon_rss`).

## Table 3 - every skip site, by the door it names and by crate

| door | skip sites |
|---|---|
| vocabulary GGUF (`vocab_gguf`, `present_gguf`, `vocab_file`) | 397 |
| another `apparatus::present` / `applies` / `absent` | 81 |
| cgroup / process host (`room_for`, `HostProcesses::new`, a fixture) | 59 |
| confinement boundary (bwrap) | 8 |
| model server (`skip_live_test`, `apparatus::probe`) | 7 |
| real session store | 4 |
| MiniLM checkpoint | 1 |
| **total** | **623** |

| crate | skip sites |
|---|---|
| harnessd | 415 |
| tools | 103 |
| turn | 57 |
| llama | 19 |
| tui | 8 |
| bridge | 7 |
| letibot | 4 |
| embeddings, provider, tokencore | 2 each |
| http, opencode, room, websearch | 1 each |

The two tables disagree in one direction only: 67 sites are answered by a helper in another file
(`Fixture::new` -> `crate::vocab_gguf()`, `room_for`, `skip_live_test`), which the scan cannot
follow and the lint can. The lint's answer is the authority: it passes.

## The guard

`crates/testenv/tests/silent_skip_lint.rs`, alongside `spawn_lint.rs`:

> **`every_test_that_skips_on_missing_apparatus_goes_through_the_one_door`** - for every
> `#[test]` in every `.rs` file under `crates/`, the body must reach a door: name
> `apparatus::`, or call a function defined in the same file that does, or call one of the
> seven doors that live in another file (`room_for`, `vocab_gguf`, `vocab_file`,
> `present_gguf`, `present_file`, `skip_live_test`). A body that skips by hand - an `if` on a
> presence probe with a `return`, a `let Some(..) = … else { return }` - and reaches no door
> is a failure, as is a hand-written skip sentence.

Two supporting tests keep it honest:

- `the_lint_sees_a_hand_written_skip_and_passes_a_routed_one` - the shape it refuses and the
  shape it accepts, in isolation.
- `every_door_in_another_file_is_really_a_door` - each name in the list is read out of the tree
  and must resolve to a function whose body names `apparatus::`, so the list cannot drift into a
  bare allowlist.

The lint was proved red on a planted file (`crates/tools/tests/zz_planted_skip.rs`, an `if
!bwrap.exists() { return }` with a skip sentence), which it reported by file and test name, and
green again once the file was removed.

## How to add a skip

```rust
use letibot_tokencore::apparatus;

// Something a box may or may not have, in a person's words:
let Some(gguf) = letibot_harnessd::vocab_gguf() else { return };   // a door, already
let Some(_) = apparatus::present("a cgroup v2 subtree this user may write", here) else {
    return;
};

// A server: a short connect, never a turn that waits it out.
let Some(_) = apparatus::probe("a model server", "127.0.0.1:8080") else { return };

// Already discovered absent, with cleanup to do first:
apparatus::absent("an unprivileged uid, whose mode bits bind");
```

A fixture that answers `Option` should end in `apparatus::present(...)` (see
`crates/harnessd/tests/support/room.rs::room_for`), so a caller's `let Some(..) = … else { return }`
is already going through the door. If a crate cannot name `letibot-tokencore`, add it as a
**dev-dependency** - do not re-spell the skip.
