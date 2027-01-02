# agents.md

Orientation for an agent working in this repo: the shape of the code, the operator's rules, the
rakes already stepped on. Design writing lives in `docs/`.

## What this is

A local coding-agent harness in two processes. `harnessd` (crates/harnessd) owns sessions, the
hash-chained ledger, the model connection and the permission gate. The TUI (crates/tui) is one head
that attaches to a daemon over a unix socket, so closing it mid-turn does not stop the turn. The
wire contract is `crates/sessionlog/src/protocol.rs`. The daemon accepts a head on a different
`PROTOCOL_VERSION` and logs it; judging the skew is the head's job (the TUI goes read-only on an
older daemon).

## Layout

| crate | role |
|---|---|
| vt | terminal screen model: bytes applied to a grid |
| transcript | item model (user/assistant/tool rows), media types, citation-fence rule |
| tokencore | vocabulary trait, byte vocabulary, ledger, token region, store, `apparatus` |
| llama | GGUF vocabulary backend (llama.cpp FFI); the only crate linking llama.cpp |
| dialect, dialect-glm, dialect-qwen | prompt templates per model family |
| http | blocking HTTP/1.1 client and the one retry rule |
| provider, backend | model endpoints, and the abstraction the daemon talks to |
| embeddings | embedding endpoint client |
| websearch, webfetch | tool backends; webfetch is the curl-subprocess reader-mode fetcher |
| turn | agent loop: engine, tool loop, compaction |
| sessionlog | hub, store, wire protocol, events, `testing.rs` fixtures |
| tools | the tool union: builtins, exec and confinement, adjudication |
| code | code-intelligence helpers |
| github | GitHub reviewer seat: pull requests behind one trait |
| metrics | event table and the one way to send an event |
| flowy, room | fabric seat as a monitor, per-tag rooms |
| plugins, plugin-sdk, builtins | wasm panes and hooks, guest SDK, layers compiled into the binary |
| workflow, workflow-host | workflows in wasm: the guest SDK and its wire types; the journal, the driver and the step runner |
| tui, ui | the head (`app/` is the brain), editor and drawing pieces |
| leticode-config, claude, opencode | instruction files a seat reads, and the two conversation importers |
| bridge, letibot | Claude Code bridge tools, the `letibot` CLI |
| harnessd | the daemon binary |

Elsewhere: `docs/`, `scripts/` (source of the `letibot` and `leticode` wrappers), `tests/`,
`config/`, `plugins/`.

Raw experiment data, score files and the settled-TODO history are not in this repo: they are in the
operator's private archive (`hands-off/letibot/`). A settled TODO entry is deleted from `TODO.md`; its
commit message carries the settled line (what closed it, the commits and tests).

## How it runs on this box

`~/bin/letibot` and `~/bin/leticode` are wrappers (copies in `scripts/`) that start or attach to
the folder's daemon and exec the binaries from `target/release`.

- `cargo build` does not change what the operator runs. After a TUI or daemon change, also
  `cargo build --release`.
- A rebuilt binary does not replace a running process. `/proc/<pid>/exe` showing `(deleted)` marks
  a stale process.
- One daemon per folder. `letibot --status` and `letibot --stop` act on this folder's daemon.
- The model server on 127.0.0.1:8080 is protected: never kill or restart it. Tests named `*_live.rs`
  do real I/O against it or the network. Scope runs to the crate you touched (`cargo test -p
  letibot-tui`), not the workspace.

## Quick gate

What a branch must pass to LAND, with the review. The merge queue runs these in its own landing
worktree after rebasing an approved branch onto the target's tip, and the first failure parks the
branch. They are read from `main`, so a branch cannot lower the bar it is judged by; the queue reads
the first fenced block under this heading, one command per line. Keep this one minutes: the suite is
what `## Full gate` is for, and a green landing does not wait for it. A gate on this box takes
`/build/gate.lock` first. One deadline (thirty minutes, or `[queue] gate_deadline_minutes`) covers
the whole run, not each step.

Every step is handed `LETIBOT_GATE_BASE` - the target sha the branch was rebased onto - and
`LETIBOT_GATE_CHANGED`, a file of the paths the run changes, one per line. That is what lets a test
step aim itself instead of running the world; `scripts/quick-tests.sh` is this project's.

```sh
sh scripts/check-fmt.sh main
sh scripts/check-test-attrs.sh
sh scripts/clippy-gate.sh --workspace --all-targets --features local -- -D warnings
sh scripts/quick-tests.sh
cargo build --release --bins --features local
sh scripts/check-dist-names.sh --built
sh scripts/install-gate-build.sh
```

- `scripts/quick-tests.sh` maps `LETIBOT_GATE_CHANGED`'s paths to the crates they are in and runs
  `cargo nextest run --profile gate -E 'rdeps(<those crates>)'`: the touched crates and everything
  that depends on them. A change to a manifest or the nextest profile runs everything; a change to
  prose runs nothing and says so. `--print` says what it would run and runs nothing.
- `scripts/check-test-changes.sh` runs last, after the steps and before `GREEN`, and is deliberately
  NOT a step of this block: the steps are read from `main`, so a branch could not gate itself, and in
  the queue the reviewer already answers for a changed test. It asks `letibot-test-changes` (the
  workspace bin these steps build) what the landing DELETES, RENAMES or REWRITES over `BASE..HEAD`,
  and a scripted run has nobody to ask: any flag is `GATE NOT GREEN`, with the test named.
  **What carries a flagged landing is a citation, not a sentence the author writes:
  `LETIBOT_TEST_CHANGES_OK="approved #<seq>: <why>"`** (ruled 2027-01-01, after three packages
  self-approved in one day, one of them attributing its own words to the operator). `#<seq>` is a
  message in the room's own log - the record `room_read` reads - and `scripts/room-approval.py`
  resolves it read-only and accepts it only when the author is the lead seat
  (`LETIBOT_TEST_CHANGES_LEADS`, default `cc@letibot,letibot@lab2x1`, matched with the seat's box
  suffix too) or `operator`, and the message names this branch or its package name. Anything else -
  no citation, a message by the package's own seat, a lead's word for another branch - prints
  `test changes: UNAPPROVED (<why>)`, the tests still run, and the verdict is not GREEN. A run on a
  box with no room log (`rcheck-iso.sh`, a check box) takes the pair the resolver read where the log
  IS and is judged by the same two rules, with the record naming who resolved it; the merge queue
  reads the variable nowhere, and `scripts/gate-env.sh` keeps it out of every step of both gates,
  because a queue gate has no person in front of it to write an approval.
- The build and the install are here, not below, because the install is the LANDING's: it copies
  what this gate built into `target/release` after the push (`install-gate-build`), and a project
  whose quick gate does not build has nothing to install. `Full gate` keeps the same line, where it
  is documentation - the queue runs a project's install steps with its landing, from whichever
  section declares them.

## Full gate

`main`'s own health, judged after the landings. These are the whole gate - the same steps by hand,
and today's gate unchanged. The queue runs them on the target's tip, batched: one run covers every
landing since the last tip it judged, and it starts when there is nothing left to land. It runs in
the gate's one slot per repository, so a full run and a landing's gate never overlap; the batching
is what keeps a landing from queueing behind one. The first failure makes `main` red; when the tip is
the queue's own landings it is bisected (the failing step re-run at the midpoints of the batch), the
first landing that broke it is reverted with `revert: <subject> - full gate red at <sha>`, and the
session that landed it is told. A red no landing caused is parked on a person. The section is read
from `main` too.

```sh
sh scripts/check-fmt.sh main
sh scripts/check-test-attrs.sh
sh scripts/clippy-gate.sh --workspace --all-targets --features local -- -D warnings
LETIBOT_REQUIRE_APPARATUS=1 cargo nextest run --workspace --no-fail-fast --features local --profile gate
# ^ also runs tests/launcher.sh and tests/rrun.sh, from crates/tools/tests/shell_suites.rs
LETIBOT_REQUIRE_APPARATUS=1 cargo test --workspace --doc --features local
cargo build --release --bins --features local
sh scripts/check-dist-names.sh --built
sh scripts/install-gate-build.sh
```

It runs on this box or the host `[queue] gate_host` names, never on GitHub Actions. `docs/gate.md`
covers the two tiers, the variables and gating by hand.

- `check-fmt.sh` format-checks only the Rust files the change touches. The tree is not rustfmt-clean.
- `check-dist-names.sh --built` holds `install.sh`, `make-dist.sh` and the release workflow to one
  list of names, and fails when the build left a compiled binary under a launcher's name
  (`letibot`, `leticode`). The multicall is `letibot-multi`.
- `check-test-attrs.sh` rejects a `#[test]` not on a function of its own. Two attributes separated
  only by comments attach to one function and one test stops running.
- `clippy-gate.sh` touches every workspace member's root first. A warm target dir otherwise answers
  `-D warnings` from a fresh plain-clippy fingerprint and lints nothing.
- The clippy line exempts nothing. A lint that is genuinely wrong for one function is an
  `#[allow]` on that function with its reason in a comment, never a hole in the gate's flags.
- `LETIBOT_REQUIRE_APPARATUS=1` turns a test's missing-apparatus skip (no vocabulary GGUF, no cgroup
  v2 subtree, no store fixture) into a failure. Without it a skipping test returns and counts as
  passed. Apparatus the platform can never have goes through `apparatus::applies` and is not
  refusable.
- The test step runs `cargo nextest`, and `.config/nextest.toml`'s `gate` profile is what it runs:
  each test in a process of its own, many at once, no retries, no fail-fast, and a test still going
  after ten minutes killed as a hang. A box without nextest cannot gate: install it with
  `cargo install cargo-nextest --locked`, and `scripts/gate-at.sh` refuses by that sentence rather
  than letting `cargo` answer `no such command`. A test that cannot share the box with another test
  process is in the profile's `serial` group (`max-threads = 1`); a test that only passed because
  libtest's `--nocapture` ran the binary serially belongs there, and fixing it (its own temp dir,
  its own port) is the better answer.
- Doc tests are libtest's, and nextest does not run them: the `cargo test --doc` line beside the
  nextest step is what keeps them in the gate.
- The shell suites are in the nextest step. `tests/launcher.sh` and `tests/rrun.sh` run from
  `crates/tools/tests/shell_suites.rs`, because `scripts/letibot` and `scripts/rrun` decide a run
  before any Rust executes and no `#[test]` reaches them. Each needs `bash` and `python3`, and
  without them the test skips loudly through `apparatus`.
- Each of the `build.rs` scripts bakes the llama.cpp it first found into an rpath, and cargo does
  not see that input change. If vocabulary targets are red on a box with a working llama.cpp, set
  `LETIBOT_LLAMA_DIR` and `LETIBOT_LLAMA_LIB` on the build steps or delete that worktree's `target/`.
- `crates/turn/tests/restore.rs` real-store tests read the operator's `sessions.db` and run only
  with `LETIBOT_CHECK_REAL_STORE=1`. Run them by hand on the box that has the store:
  `LETIBOT_CHECK_REAL_STORE=1 cargo test -p letibot-turn --test restore -- --nocapture`.
- The queue builds with `CARGO_TARGET_DIR=<landing worktree>/target` (`GATE_TARGET_DIR`).
  `install-gate-build.sh` copies the built binaries into the main tree's `target/release` beside the
  name and renames, since a running binary rejects `cp` with `Text file busy`. A running daemon keeps
  the old binary until `letibot --stop && letibot`.

## The operator's standing rules

- The conversation is one record for the operator and the model: one event is one row, and that row
  is exactly what the model was sent, shown verbatim. No operator-only row restates an event the
  model also got. A daemon fact the model is not told goes to the status line, the edge or `/notes`,
  not the transcript. Verbosity only hides or folds rows; it never draws a second version.
- Work in a worktree `~/Projects/letibot/wt-<topic>` beside the main checkout
  (`~/Projects/letibot/letibot`), on a topic branch. Merge to main only with explicit approval.
- Commits: lowercase subject saying what changed, short optional body, no `Co-Authored-By` or any
  attribution trailer.
- Never `git -c` inline config. Never bypass hooks.
- Build machines lab2x1, lubuntu1 and lubuntu2 may fetch build dependencies without asking. Any
  other network egress asks first. lubuntu3 is never used.
- Agents test the crates they touch (`cargo test -p <crate>`), push a branch, enqueue it (the
  bridge's or the seat's `queue` tool, `action: "enqueue"`), wait on the row (`letibot-mcp
  wait-queue <repository> <id>` in the background: 0 landed, 10 rejected, 20 red) and report its
  tip. They never run a full gate and never push `main`. The queue gates approved branches as one
  stack (`[queue] gate_train`, `docs/gate.md`). Where it does not, the lead stacks them and runs
  `scripts/gate-at.sh` once, because parallel workspace runs choke the box. That script runs the
  merge gate below but the install, judged by exit status. `scripts/rrun NAME WORKTREE --host H
  [--target DIR] --gate` runs it through `cargo test` on a fleet host (default lab2x1).
  The Mac runs only platform-touching tests.
- Agents never type into a session's head over tmux (`tmux send-keys`). A head cannot tell typed
  text from the operator, so it is stored as the operator's words. Use the bridge (`leticode_send`)
  or the room.
- rano changes go as a branch plus a DM to `cc@rano` for review. No push to rano `master` and no
  bump of the rano `rev` in the crates' `Cargo.toml`: `cc@rano` owns that tree and decides what
  lands in it.
- Never install a binary under a launcher's name (`letibot`, `leticode`). The launchers are the
  scripts in `scripts/`, the multicall is `letibot-multi`, and an ELF over the launcher breaks every
  command a person types (`letibot: no such role: --continue`).
- Never stage the operator's WIP in other checkouts (e.g. `~/Projects/rano`).
- The shell adjudicator refuses compound commands with parameter expansion (`$var`, `$(...)`). Write
  literal spellings chained with `;`.
- Pushing: a top-level seat gets `GH_TOKEN` and a credential helper (`crates/tools/src/exec/seat.rs`).
  A child session cannot push. Push only when asked.
- Comments are 2-3 lines and say why. `scripts/comment-blocks.py count|list FILE...` finds longer
  blocks. `scripts/same-code.py BASE [PATH...]` proves a comment-only change leaves the code tokens
  identical.

## Rules from the 2026-11-16 review

`docs/review/2026-11-16-letibot.md`, section 4. Fix-only phase until critical and high are closed
(`docs/PLAN.md`).

- A commit that tightens a rule lists the rule's callers in its message, and each caller gets a
  test that crosses the seam (I104). A new variant of a wire enum lands with its `since` row, or a
  bump test refuses it.
- One mechanism per job (invariant I36). A change that adds a second mechanism for a job deletes
  the old one in the same branch, or adds an equality test that holds the two together (the fence
  against `secret_hit` is the model). Review asks "what else does this job" first.
- Tests do not read live box state. `letibot-testenv` (a dev-dependency) holds the rule:
  `command` spawns without the session's `LETIBOT_*` doors (apparatus paths kept), `isolate` takes
  them off the whole test process and moves its XDG dirs to a scratch, and `EnvGuard` is the one
  lock a test holds to change the environment. A lint refuses a `tests/` file that names a letibot
  binary without it. A test that needs the box declares it as apparatus. A missing apparatus is
  Blocked, never a pass, never an early return.
- An accepted flag or field applies or refuses. "Warn and continue" is not an outcome. A timeout
  says "may have run", never "did not". A fan-out checks each child's actual model, mode and exit
  against what it asked for before it uses the result.
- A live regression's fix is built and installed at once, while its gate runs. The fix also goes on
  the review's finding list.
- Review results live in markdown under `docs/review/`, never only in a transcript. Findings are
  filed in `TODO.md` in full.

## Patterns that recur

A test asserts what it can prove on the machine it runs on. A panic because the box lacks a GGUF,
a cgroup v2 subtree or a session store reports absent apparatus as a failed assertion. Use
`letibot_tokencore::apparatus`:

```rust
let Some(_) = letibot_llama::apparatus::present_gguf() else { return };
let Some(_) = letibot_tokencore::apparatus::present(
    "a process-lifetime tree (cgroup v2; process groups on macOS)",
    letibot_tools::host_tree().is_ok(),
) else { return };
```

The skip is loud and says `THIS IS NOT A PASS`. `LETIBOT_REQUIRE_APPARATUS=1` makes it a failure.
`LETIBOT_REQUIRE_MODEL=1` does the same for the model server skip. A configured endpoint that
refuses is not apparatus: with `LETIBOT_COMPLETION_URL` set, silence is a failure. Unset, it is a
default nobody asked for.

A second copy of a list drifts. `SettingRow::choices` carries the daemon's closed set of names with
the setting. The head renders those, never a local fallback list.

Screens and cards differ. Full-body screens (help, stats, session picker, panes) replace the
transcript. Cards (permission ask, sudo prompt, mode card) ride in the ask card's slot with the
transcript visible, and share its fit-loop protection. One list on screen at a time: every opener
closes the others, and a card steps aside while a decision is up.

Key ownership: decision ladder, then session picker, then other cards and panes, then composer. An
open decision owns Enter even with a line typed. A line naming an option answers it, any other line
stays in the composer. New screens join the Esc-close block, the scroll guard if full-body, and the
wheel router. A test walks every pane to check the wheel does not reach the transcript.

Behind a running turn the operator's queue is one message. Consecutive operator prompts coalesce
(`Pending::absorb` in the engine, `submit()` in the mirror). Notices (harness injections, monitor
firings) stand alone and split the run. Alt+Up on an empty composer recalls the queue and sends
`WithdrawPrompts`; plain Up only walks history. `retire_pending` retires a queued row's echo by exact match or front-strip.

Never show a button the gate would decline. The permission ladder orders its rules: tier first
(`AlwaysAsk` offers allow_once/deny/deny_and_tell), then exec class (a shell never takes a session
grant), then the mode's grant scope: `permission_options` at a `Session` point,
`once_only_options` at a `Once` point. Keep both guards in step.

Click arithmetic is recorded by the frame, not recomputed. A click arrives without a repaint, so
`App::screen` (`crates/tui/src/ui/screen.rs`) stores what a click needs. Trust a card's click only
when the whole card survived the frame.

The fit loop drops rows in a fixed order: completions, hint, notice, composer height, stuck line,
box, then the card. New chrome joins that ladder deliberately.

TUI tests live in `crates/tui/src/app/tests/` and assert on rendered screens. Helpers: `app()`,
`hello()`, `brief()`, `typed()`; `a.screen(w, h)` returns the lines and records click facts. A
refusal is checked through `a.notice`. Mirror an existing test.

A sessions-tree row is not a session. `App::session_rows()` returns `Vec<SessionRow>` mixing project,
`system`, group and session rows. `SessionRow::idx` indexes `App::sessions`, the row's position does
not. `App::placements` decides where a row goes. `sessions_feed` ships the marks to the built-in
layer. The head and the plugin layer draw rows twice, held together by
`sessions_list.rs::the_heads_list_and_the_plugins_list_draw_the_same_rows` and committed pictures
re-blessed with `LETIBOT_BLESS=1 cargo test -p letibot-tui sessions_list`. `letibot --sessions`
(`harnessd::cli`) is a third shape over the same marks.
Packages of OTHER daemons are not in `App::sessions`: `App::fleet` (read in the background by
`letibot_bridge::fleet`) draws as a `packages in other daemons` node after the projects, in both
drawings, and Enter says the attach command. The feed carries the fleet rows already worded.

webfetch's curl transport resolves then pins (`--resolve`), refuses private addresses (the model
server on loopback is why), walks redirects manually, caps the body, and splits curl's metadata by
a `-w` sentinel with `rfind`, so a forged body cannot lie about headers.

## Rakes

- Notes are not in this repository. The `notes` tool commits into a separate checkout
  (`letibot notes path`, `docs/notes.md`), and `.letibot/` is gitignored. Agent scratch and
  write-ups go in `scratch/` or their own repository, never in a commit here.
- `scratch/` is gitignored. `answer-key.tsv`, which a test reads, lives at
  `crates/tools/tests/data/`. Nothing in the build reads `scratch/`.
- Test targets that load the GGUF abort with a CUDA error while the model server holds the GPU.
  `grep -li gguf crates/*/tests/*.rs` finds them. Run `--lib` and named non-model `--test`
  targets instead.
- htmd keeps `<script>` content by default. webfetch passes `skip_tags`
  (script/style/noscript/template) and a test pins it.
- Rust `format!` needs `%{{http_code}}` to emit curl's `%{http_code}`.
- The curl option is `--dump-header`, singular.
- readable-rs is rejected (yanked `kuchikikiki`). webfetch uses dom_smoothie, htmd and html2text.
