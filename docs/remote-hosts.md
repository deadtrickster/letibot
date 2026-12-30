# Remote hosts: sessions and children that run on another machine

Every `hosts.toml` key: [config/hosts.toml.md](config/hosts.toml.md) (`letibot --config-reference hosts.toml`).

A remote host is a **placement**, as a firecode VM is (`crates/tools/src/firecode.rs`,
`Placement::Firecode`): the session's harness, model connection, store rows and gate stay in the local
daemon, and its **tool calls** - `bash`, `read`, `write`, `edit`, `grep`, `glob`, jobs - run on the remote
machine through an `ExecBackend` that speaks ssh where firecode's speaks `firecode in`.

* **No letibot on the remote**: it needs `sshd`, `bash`, `git`, coreutils and the work's own toolchain.
* **No keys leave this box**: the remote sees commands and files, never a model call.
* **Everything above the backend works unchanged**: `task_result`, activity, `wait`, the todo board,
  compaction, resume.
* What the machine's own toolchain is, is the point: a GPU box's models, a Linux box's cgroups.

## Hosts

`~/.config/letibot/hosts.toml`, the operator's file - never a project's, because a repository must not be
able to name a machine to run on:

```toml
[host.lab2x1]
hostname    = "lab2x1"                         # what ssh connects to; defaults to the table name
user        = "dead"                           # defaults to ssh's own
key         = "~/.config/letibot/keys/lab2x1"  # the default when the line is absent
path        = ["~/.cargo/bin"]                 # in front of the remote PATH, expanded THERE
root        = "~/letibot-remote"               # where remote worktrees live (default)
mise        = "~/.local/bin/mise"              # the toolchain wrapper; `false` turns it off
reserve     = 4                                # cores held back for the owner
flags       = ["heavy", "tmpfs"]               # what the machine is for
never_touch = ["etcd", "pgfuzz"]               # names letibot must never signal, stop or remove
rustc_wrapper = "~/.cargo/bin/sccache-rustc"    # cargo's RUSTC_WRAPPER there: the compile cache
sccache_dir  = "~/.cache/sccache"               # the cache it writes, bound read-write in the view
cargo_home   = "~/.cargo"                       # the registry and git db every session there shares
stable_paths = true                            # one fixed name for every session's tree, for a shared cache
owner        = "lab2x1@lab2x1"                 # the seat to ask about this box's hardware and services
owns         = "GPUs + serving units"          # what that seat speaks for here, in the operator's words

[local]                                        # THIS box, and not a placement
never_touch = ["etcd", "pgfuzz"]
owner       = "lab2x1@lab2x1"                  # who owns the box the daemon runs on
```

Fifteen keys, and an unknown one is **refused by name** rather than ignored: a typo places a session on a
machine nobody named, or points ssh at a key nobody meant. `reserve` is a whole number of cores and
anything else is refused rather than defaulted - a `reserve = "two"` read as zero is a scheduler that
believes a busy machine is empty. `flags` and `never_touch` use the `path` grammar (quoted strings on one
line) and are refused when half a list parses. `stable_paths` is `true` or `false` and nothing else;
[fixed paths](#fixed-paths-so-two-sessions-can-share-a-build-cache-stable_paths) says what it does.

`owner` is a seat handle - `name@box` - and a half one is refused, because the sentence it feeds ends in a
dm to that name. `owns` says what that seat speaks for here; empty is the whole box. The room reads both:
`room_who` draws them on its box's group, and the host room's refusal of an unaddressed line names that
seat as the one to dm (docs/room.md). Nothing is guessed: a box with no `owner` line has no owner as far as
the room is concerned, and a seat asking about it is told to ask the operator.

`path` is the one list: directories in front of `PATH` for every command the session runs there - its
calls, its jobs, and the `git-upload-pack` its branch comes back through. A login shell does not always have
the toolchain's directory. The entries are expanded by the **remote** shell, once, so `~` is that machine's
home.

`[local]` is not a `[host.…]` block: nothing connects to it and it is not a placement. It holds the one
list a process record on this box is checked against; absent is no declaration, not a default.

### The operator's own ssh material is never read

A rule about letibot's own reads, enforced in the command line and in two refusals:

* **`-F /dev/null` on every invocation**: the operator's ssh client config is not read at all - not its
  `Host` blocks, not its `ProxyCommand`s, not its `IdentityFile`s.
* **letibot's own known-hosts file** (`~/.config/letibot/known_hosts`), with `UserKnownHostsFile` at it and
  `GlobalKnownHostsFile=/dev/null`: a key accepted for letibot is not one accepted for their `git push`.
* **`IdentityAgent=none`, `IdentitiesOnly=yes`, one `-i`**: the agent holds the operator's keys and ssh
  would offer every one before the file it was given.
* **A dedicated key per host**, `~/.config/letibot/keys/<host>` by default. A `key` resolving inside the
  operator's ssh directory is refused by name even when they typed it, and the refusal prints the
  `ssh-keygen`/`ssh-copy-id` pair that makes the dedicated one.
* **A host key nobody has accepted is refused by name**, before anything is arranged on the other machine,
  with the one command that adds it:

      mkdir -p ~/.config/letibot && ssh-keyscan -t ed25519 lab2x1 >> ~/.config/letibot/known_hosts

  letibot never scans a key itself: one it trusted on its own is one nobody verified. A **hashed** entry
  (`ssh-keyscan -H`) cannot be recognised and reads as absent.

Every tool follows it: `read`, `write`, `edit`, `grep`, `glob` and the file side of every builtin **refuse a
path that resolves into that directory** - after every symlink, and for a file that does not exist yet -
regardless of mode, `allow-all` included, before any adjudicator is consulted. A `bash` command is **best
effort**: the gate refuses one whose words name an absolute path into it, but a path built at runtime
(`p="$HOME/.s""sh"`) is not something a matcher can see.

### What a connection costs

One TCP connection per host **per daemon**: `ControlMaster=auto`, `ControlPersist=120`, and a `ControlPath`
under letibot's runtime directory named by the host **and the daemon's pid** - `ssh-<host>-<pid>-call.sock`,
with `ssh-<host>-<pid>-git.sock` beside it for the `git fetch` this process does not start and so cannot
count. That directory is created 0700 (`remote::private_rundir`): the socket is a handle on every
session's connection to that host, and the runtime directory is `/tmp/letibot` when `XDG_RUNTIME_DIR` is
unset. A command costs a round trip rather than a handshake, no two daemons queue for the same ten
sessions, and git cannot be the ninth session on the call master.

`BatchMode=yes` and `StrictHostKeyChecking=yes`: a host that wants a password or a host-key confirmation is
**refused by name**, never prompted for, because a daemon has no one at a terminal. `ConnectTimeout=20`,
`ServerAliveInterval=5`, `ServerAliveCountMax=3`: a connection that is up is not a host that answers.

## Where it is asked for

| who | how |
|---|---|
| the operator | `leticode --host lab2x1` - a session whose tools run on lab2x1 (like `--vm`) |
| the operator, in a VM | `leticode --host lab2x1 --vm` - a guest booted by lab2x1's own `firecode` |
| a model | `task { where: "host:lab2x1", … }` - a child placed there (like `where: "firecode"`) |
| a model, in a VM | `task { where: "host:lab2x1:vm", … }` - a child in a guest on lab2x1 |
| Claude Code | `leticode_start { host: "lab2x1", vm: true, … }` - the bridge passes both flags |

`host:NAME` is also spelled `remote:NAME`, and `--where host:NAME` is the same act as `--host NAME` - one
rule, the name checked against `hosts.toml` in both places. A child of a remote session runs on the same
host unless it asks otherwise; a child of a session in a guest there gets a guest of its own.

A placement is a fact of the **daemon**, not of a session: `--host NAME` sets `Remote(NAME)` for the
process, and `SessionWiring` carries model, dialect, endpoint and workspace and no backend, because there
is one backend per process. So the daemon writes it down - `letibot_sessionlog::placement`, a file named
`<socket>.placement` beside the socket and beside the folder's lock, holding `socket <dev>:<ino>` - and a
record whose socket is not the inode at that path reads as absent. The inode is what stops a daemon killed
with SIGKILL from leaving a line the next daemon's listener makes look true, with the bridge then letting a
package run here while its caller believed it was placed. It is written after the bind, so a refused second
start cannot clobber a live daemon's record, and the window before the write fails closed: unknown is
refused in both directions.

The session's row keeps the placement it last ran at (`session.placement`), written each time it opens. A
daemon started on a stored session with no `--host`, `--vm` or `--where` takes it from there, so a restart
and an attach land on the same machine. `--where host` moves the session here, and a recorded host that is
no longer in `hosts.toml` refuses the start.

## The tree: git, both ways

The remote works on a **checkout**, not a copy of the local folder:

1. On placement, the local HEAD (and its branch) goes over as a `git bundle` into `root/<repo>.git` - a bare
   mirror, created on first use - and is checked out as a worktree `root/<repo>/<short id>` on branch
   `remote/<short id>`. In a guest it is a **clone**: a copy of a linked worktree carries no repository.
2. The session works and commits there.
3. When it ends - or when asked - its branch comes back with `git fetch` as `remote/<host>/<short id>`. That
   branch is the result: the parent reviews it and merges what it wants. The daemon's own close
   (`SshBackend::settle`, and the daemon's last act, which is what a `--stop` reaches) leaves what it did in a
   record beside the local repository's git dir, one per session: the branch home or not, and its own sentence
   - what the sweep freed, and any process it found still running there, read at the sweep's own end.
   `leticode_stop` of a placed session waits up to 60 s for that record and reports it, because a sweep run
   beside the close read the close's own marked ssh steps on the host as a process of the session still running
   there; only a daemon that never settles falls back to the stop's own `collect`. That fallback and the
   daemon's fetch can overlap, and say the branch is here rather than that a fetch found no ref: the door that
   wins takes a clean checkout with it and the mirror ref goes with the tree. A session stopped before any
   could run is collected by name instead - `leticode_collect {session, host}` - since the placement's host, id
   and repository outlive the daemon that made it; asked once the branch is here, it says where it is.

Uncommitted local changes are **not** carried: the placement says so, with the list. A folder that is not a
git repository is refused. `.letibot-remote/` (the session's job directory) goes into the checkout's
`info/exclude`, so it never shows as a change.

The mirror is made by one placement and the bundle belongs to one: the mirror step loops until
`<mirror>/objects` exists rather than testing the directory, and the bundle is
`incoming-<pid>-<counter>-<short>.bundle` - a shared name hands a placement that loses the race a checkout of
somebody else's commit, silently.

### One tree, three spellings

| spelling | who uses it |
|---|---|
| the placing box's workspace | the daemon: the store row, `leticode_start`'s `worktree`, the branch that comes home |
| the checkout on the host | every read, write, listing and `git fetch`, and every command's `cd` |
| the fixed name, on a `stable_paths` host | the session's own tools inside the view |

A relative path has always meant the last of these, else the one before it. An absolute path is the host's
filesystem, whichever spelling it carries - and the first is what a model is TOLD by the box that placed
the session. A first turn that took it literally ran `cd <the placing box's worktree>` on the host.

* **The prompt names the tree the tools read**, and the machine:

      Session `s-…` works in `/home/dead/letibot-remote/par-wake/14351059`, on `lab1x2`: every tool call of
      this session runs there and reads that tree, so spell paths relative to it.

  That is `Config::tools_workspace`, set when the tools are placed.
* **A path under the placing box's spelling means the checkout.** `SshBackend::spelled_here` is told that
  workspace once, in both its names where one directory is reached through two (`lab2x1.h.khaprov.com` ->
  `.home.`), and a `cwd`, `read`, `write`, `list` or `stat` under it is translated before the call leaves.
  It is not one of the gate's owned roots: those name directories that exist on the host, and a directory
  of that name there is the host's own tree.
* **A command's own words are never rewritten.** `cd <the placing box's path> && …` runs as spelled and
  fails as spelled.

The ordering needs none of this. The daemon binds its socket *before* it opens its first session, which is
where the placement happens, so `leticode_start` queues model, mode and brief while the checkout is still
being made - and nothing of the session runs until the harness exists. When the checkout cannot be made the
open fails, and the daemon's goodbye to a head on that socket carries the placement's own refusal, step by
step (`Hub::close_saying`), not `daemon shutting down`. `crates/harnessd/tests/remote_first_turn.rs` holds a
fake host at the checkout step and pins both.

## Jobs and processes

A command is `ssh host 'cd <worktree> && bash -lc …'`. A background job runs remotely under `setsid`, with a
launcher, a pid file, an exit file and its output in `<worktree>/.letibot-remote/jobs/<id>.out`, so it
survives the connection and this Mac sleeping; `job_output` reads the file, `job_kill` kills the group, and a
run the daemon loses track of is found again from those files. `wait_job` polls the exit file every 120 ms,
the one cost of this shape.

* **The deadline is armed on the remote**, as a detached `sleep … kill` over the same connection: a local
  thread would die with this daemon while the process it guards does not.
* **A group kill only when the pid leads one**: `kill -TERM -<pid>` on a pid that is not a process-group
  leader signals *this shell's* group, so `ps -o pgid=` is asked first.
* **A command the model runs is wrapped** as `setsid bash -c 'echo $$ > <file>; ( <cmd> ); …'`, and the file
  is removed when it ends normally, so a stale id can never be signalled later.

`monitor` refuses by name on a remote host: there is no monitor mechanism there. `task_start` from a remote
session is refused too - it makes worktrees with the local `git` against a local path; the way to a remote
child is `task`. A command's stderr arrives merged into its stdout, because ssh carries one channel.

**A host has no cgroup, so a session's processes are found by a mark.** Every command carries
`LETIBOT_SESSION=<the session's id>` in its environment (`Ssh::with_mark`), which means everything the
command forked carries it too, at any depth - the one thing that distinguishes this session's build from
the operator's own on the same machine. When the session ends, `Ssh::end_session_processes` reads that mark
in one bounded call: `/proc/<pid>/environ` where the host has one, `ps eww` where it does not (a Mac), TERM,
wait, then KILL - and answers with what is LEFT rather than with what it signalled. Two doors reach it,
because a stop reaches neither the other: the session's own close (`SshBackend::settle`, which also brings
the branch back), and the daemon's last act (`remote::placements_down`, from `Sessions`' guard and the
forced exit), since `--stop` closes no backend at all. Without the second door a stopped package's shells
kept running for hours on lab2x1, in a placement directory that had already been removed. A process that
clears its own environment is out of reach and the sentence says so; a guest's processes are the guest's
and end with `firecode down`.

A **`fanout` branch is a job of another host's table**, so it cannot be waited on from here: `jobwatch`'s
watcher thread blocks in `ProcessHost::wait_job` on this session's host, which answers `NeverStarted` for a
handle that lives in `RemoteProcesses` on that machine. The seam that settles it is `exec::host::Aggregate`
- one handle in this session's table, held in a second map beside `jobs` that every read path asks first
(`ProcessHost::hold`) - so `jobwatch`, `job_output`, `job_kill` and `job_wait` are unchanged code, and
`fanout` blocks for its answer, capped by `deadline_s`. A composite process host was the obvious design and
is not needed.

## Permissions

The remote host is not a boundary the way a VM is: it is the operator's machine with the operator's files. A
remote session gets the **same gate as a host session** - the modes, the always-ask list, the corpus - with
the remote host named in every card. A per-host `trust = "allow-all"` is not built.

A command does run inside `bwrap` **there**, when the host has it (RH3), with the view a local confined
session gets - the checkout read-write at its own path, the system roots and the toolchain read-only, and a
`$HOME` that is letibot's own (`<root>/.letibot-home/<short>`). `confine.rs` renders the same `Piece`s for
either medium (`Bwrap::wrap`, `Bwrap::remote_pieces`), so the binds are spelled once; the keep-list is the
**far** shell's, and `CARGO_HOME`/`RUSTUP_HOME` are set to the grants or a confined `cargo` finds no
toolchain. There is no `--new-session` on a remote spawn, because it would move the sandbox out of the group
`job_kill` signals. The probe is one round trip per host, cached - including a negative answer, but never a
probe that failed to answer. `docs/boundary-and-adjudication.md` has the view's contents.

`backend_confined` is **read, not asserted** (`in_vm || backend.boundary().is_some()`), so a placement that
confines nothing cannot sit at `allow-all`. A confined session's file tools see what a command sees
(`BackendError::Outside`) - the half the ssh-directory refusal cannot reach on a placed session, since that
rule resolves a path on *this* box. Still not confined: the placement's own ssh traffic, and a `--grant-ro`,
which is a path on this machine.

### Fixed paths, so two sessions can share a build cache: `stable_paths`

A compiler is handed absolute paths - the source file, `--out-dir`, `-L dependency=`, `--extern
<target>/lib*.rmeta` - and a build cache keys on them. Every session has its own checkout
`<root>/<repo>/<short>` and its own build directory, so two sessions compiling the same commit share
nothing, even with one `CARGO_HOME` and one cache.

`stable_paths = true` fixes that for one host. Every session's view mounts **its own** checkout at
`/run/letibot/work` and **its own** build directory at `/run/letibot/target`, as well as where they really
are, and `CARGO_TARGET_DIR` is set to `/run/letibot/target` inside the view. The contents are the session's
own; only the names are shared, and names are all a cache needs.

Why `/run/letibot/...`: every project view mounts a **fresh tmpfs** at `/run`, before any grant. Nothing of
that machine is ever beneath it, so neither name can be a directory the host has - a bind there can neither
shadow the host's tree nor be shadowed by it, and a grant cannot land inside one. `/run` is also where this
tree already puts the two other fixed names a session sees (`/run/letibot/agent.sock`,
`/run/letibot/home`).

One crate whose only dependency is `serde_json`, the box's `sccache` as `RUSTC_WRAPPER`, one cache
directory, one server inside each session's view on a port of its own:

| setup | the second session's compile |
|---|---|
| two checkouts, two build directories, no fixed names | requests 14, **hits 0**, misses 5 |
| `stable_paths`, build directory emptied first | requests 14, **hits 5**, misses 0 |
| `stable_paths`, build directory as the first session left it | requests 0 - cargo reuses the artifacts |
| one server OUTSIDE every view, both sessions pointed at it | the build FAILS: `Failed to write dep-info to /run/letibot/target/debug/deps/itoa-….d` |

What the fixed names do and do not change:

* The session's own tools speak them: the `bash` cwd, `read`, `write`, `grep` and `ls`, and `git`,
  which at the fixed name reports `/run/letibot/work` as the toplevel and commits there. A listing
  answers with a path the model can then read. A job's launcher is the one place with two spellings:
  its `cd` runs on the machine and names the real directory, while its helper's `--chdir` names the
  fixed one.
* Everything on this side keeps the real paths: the owner stamp's `work` and `ledger`, the branch that
  comes home, `holds`, the disk accounting under `<root>/.letibot-home/<short>`, and every file tool's own
  round trip, which runs outside the view. The build directory is that home's `target`, so nothing that
  measures or reaps a session's disk learns a new path.
* **A placement that cannot mount says so, once.** A VM's copy, a session with no exec, and a host whose
  probe failed all keep their own paths, with one note that what was asked for is not in force.
* **A cache's server must run inside the session's own view, so each session gets one.** sccache's
  server writes the dep-info and the outputs, so a server outside the view writes
  `/run/letibot/target/…` on a machine where nothing is mounted there and fails the build. On a
  `stable_paths` host the client is therefore the `sccache` **program** itself, not the wrapper
  script: `SCCACHE_SERVER_PORT` is set from the session id (22000-26095, below the ephemeral range
  and away from sccache's own 4226), `SCCACHE_DIR` is the shared directory, bound writable, and the
  first compile of the session starts the server in the view it runs in. A wrapper may pin a port,
  and one pinned port is one server for every session; where no `sccache` program can be found
  beside the configured wrapper, the wrapper is withheld and the build compiles cold rather than
  failing. The close stops the server (`sccache --stop-server` with that port), and sccache's own
  idle timeout ends one whose session died without closing.
* **Two servers over one cache directory is safe.** An entry is written to a temporary file in the
  cache root and renamed into place, so a reader sees the old entry or the new one and never part of
  either, and each server keeps its own LRU index in memory. The costs are a lost entry - a server's
  start-up scan deletes another's in-flight `.sccachetmp*` file, and sccache counts a failed write
  rather than failing the compile - and a directory that can grow past `SCCACHE_CACHE_SIZE` by what
  the other server wrote, because the two keep separate size accounts.
* A view with no network (`Egress::Denied`, which is `--unshare-net`) has its loopback down, so a cache
  client cannot reach any server: fixed paths alone save nothing there, and the wrapper is withheld.

## A VM on that machine: `--host NAME --vm`

The two placements combine into one thing: a **firecode guest booted by that host's own `firecode`**,
reached over the session's existing ssh link, with the guest as the boundary. `leticode --host lab2x1 --vm`,
`leticode_start { host: "lab2x1", vm: true }` and `where: "host:lab2x1:vm"` are the three spellings; either
flag alone is what it always was.

1. **The host is asked what it has, once per host per process**: `command -v firecode` in a login shell and
   `/dev/kvm` readable and writable by this connection's user. A host with neither is refused by name before
   anything is arranged there; a probe that did not answer is not cached.
2. The checkout, mirror and bundle are arranged as a host placement's are, with one difference forced by the
   guest: a **clone**. The guest holds a copy of the directory, and a worktree's `.git` names a directory in
   the mirror that the copy does not carry, so nothing could commit there.
3. **`firecode up --project <checkout>`** on the host; the guest holds a copy at the same path, so a path
   means the same thing on both sides.
4. **Every call is `firecode in --project <checkout> --cwd <checkout> '<script>'`**: a command, a read, a
   write, a job's launcher, a status poll, the group kill. Nothing of the session's reaches the host's own
   shell, which is the point of the guest being the boundary.
5. **On close, `firecode down --project <checkout>`**, and the guest's work is taken onto the host checkout:
   `down` leaves the tree in a sibling `<checkout>-<stamp>` when something changed, that copy's branch is
   fetched into the checkout and fast-forwarded, and it comes home as `remote/<host>/<short id>`.

The guest is the boundary, so the session is at `allow-all` inside it (`Config`'s `in_vm`), the way a `--vm`
session here is: builds and tests run without a card, and there is no `bwrap` probe because there is nothing
for `bwrap` to bound. The model, the store and the gate stay here.

The copy-out is asynchronous, so the wait is a 30 s quiet window (`VM_COPY_OUT_QUIET`): a copy still on its
way appears as `<checkout>-<stamp>`, and the close's sentence gives the `git fetch` that takes it.

## A remote is an RPC

ssh is the transport, the ControlMaster is the connection pool, the remote shell is the server.

1. **A deadline on every call**, enforced by killing the local ssh and never by trusting the remote:
   `STEP_BOUND` 20 s for every call that is not a command (a model's `run` carries it too),
   `PLACE_STEP_BOUND` 60 s for a step that is **arranging** rather than serving the session - the root, the
   mirror, the bundle hand-off, the checkout - because those wait on a host that may be building,
   `CANCEL_BOUND` 10 s for the extra call that kills a group, `POLL_BOUND` 5 s for a job's status poll,
   `GIT_BOUND` 5 min for a whole fetch - its slot wait, its run and its retry together - `MASTER_BOUND` 3 s
   for an `-O check`. A step that takes longer than half its budget (at most 8 s) is said: to the session's
   warnings when it is serving one, and to the placement's notes when no sink exists yet.
2. **Failure detection** by `ServerAliveInterval`/`ServerAliveCountMax`; a stale ControlMaster is checked and
   replaced (`ssh -O check`, then the socket is removed so the next call dials afresh).
3. **Retries follow idempotency.** `read`, `stat`, `list`, `list_tree`, `workdir`, a probe, `job_output` and
   `write` are asked **once more** on a fresh connection after a timeout or a drop. `run` and a job's start
   are **at-most-once**, because a call that dies in flight may have run, partly run, or still be running
   there. The one exception is a session the multiplexer **refused**, which never reached the shell: retried
   whatever the operation, `run` included, and then it runs exactly once.
4. **An unknown outcome is said as unknown**: *"it may have run, partly run, or still be running on HOST -
   check before running it again"*, never as a failure that implies it did not happen.
5. **Fail fast on a host that is down.** Three connection failures inside a minute open a breaker for thirty
   seconds (`rpc::BREAKER_THRESHOLD`, `BREAKER_WINDOW`, `BREAKER_COOLDOWN`) - three, because one failing step
   is already two attempts. The refusal says the count, when it opened, when the host was last reached and
   when the next probe is; after the cooldown **exactly one call** is let through as a probe, and one that
   answers closes it. A refusal from the far side never counts: `Permission denied` is a machine that is up.
6. **Cancellation reaches the far side**: an interrupt kills the local ssh *and* the remote process group. A
   call that stops answering makes one more bounded call (`CANCEL_BOUND`) that reads the group, asks `ps -o
   pgid=` whether that pid really leads one, and sends `TERM`, a second before `KILL`.
7. **Observability**: every call is recorded in a ring of 256 per process - host, step, duration, and one of
   `ok`, `refused`, `timed_out`, `dropped`, `unknown` - with the **step as a name and never a payload**,
   because a record is read by a head and printed to a log. `hosts {probe: true}` shows the last four calls
   and the three slowest per host; `$LETIBOT_RPC_DEBUG=1` prints one line per call to stderr. A job's status
   poll is recorded **only when it fails**.
8. **Back-pressure**: `MAX_SESSIONS_PER_HOST` is 8 ssh invocations at once per host per process, against
   OpenSSH's `MaxSessions` of 10 - the two left over are the master's own channel and one `-O check`. Ten
   exactly would have the *server* refuse the eleventh with `Session open refused`, which reads like a fault
   on the host. A call beyond the bound **waits for a slot under its own deadline**; `-O check`/`-O exit` take
   no slot. The git master has **a queue of its own** with the same bound (`rpc::enter_git`): `git fetch`
   starts that ssh itself, so a fanout of sessions closing at once would otherwise ask one connection for a
   session each and lose the branches the server refused. That queue's wait is the connection's own bound,
   and a retry after a refusal dials a socket of its own instead of removing the one every session of this
   daemon multiplexes over.

`crates/tools/src/rpc.rs` is the one implementation of 5-8, its state `static` and keyed by host name,
because three private breakers would mean a host that is down costs each caller its own three timeouts. The
backend, the `hosts` tool's probe and `letibot --migrate` all call it.

**A refused mux session is transport, not the command's exit.** Four sentences are read out of ssh's stderr
and told apart from a lost connection: `mux_client_request_session: session request failed`,
`mm_send_fd: sendmsg(N): Message too long`, `channel N: open failed: administratively prohibited` and
`Control socket connect …: Connection refused`. All four mean nothing reached the remote shell, so the socket
is dropped and the call retried; the sentence a model reads is *this is a refused session, not your command's
exit status*. A refused session also counts as *the host is up* for the breaker.

**A write is one ssh call, and the far side checks it before the `mv`.** The bytes go on stdin (base64, so a
short stream cannot look complete) and one script does `mkdir` → `base64 -d > <temp>` → `wc -c` → `sha256sum`
(or `shasum`, or `openssl dgst`) → `mv -f`. The temp name belongs to that attempt alone
(`<path>.letibot-<pid>-<counter>`) and a trap removes it on any exit, so a stream cut by a deadline leaves
the target **byte-identical**. The bound scales with the payload: `STEP_BOUND` plus a second per 512 KiB.

## Toolchains through mise

`mise` lives at `~/.local/bin/mise` and is **not on a non-login shell's `PATH`**, the globally installed
tools differ per machine, and a project pins its own with `mise.toml` or `.tool-versions`. So every remote
command runs as

    <mise> exec -C <the checkout> -- bash -lc '<the command>'

when the host has mise - a foreground command, a step of the backend's own work, a background job's launcher,
a probe, and git's `git-upload-pack`, spliced in by hand (`--upload-pack '<mise> exec -C … -- git-upload-pack'`)
because sshd runs it with no login shell at all.

* **`-C` must be a directory that exists**: mise refuses one that does not (`mise ERROR Directory specified
  with --cd does not exist`, exit 1), so the wrapper points at the host's `root` - which the placement has
  already made - until the checkout exists. It is the checkout rather than `$HOME` because a project pins its
  versions in its own tree.
* **A `~` in it is expanded there**, as a `path` entry is; a quoted `~` is a path mise resolves against the
  wrong directory.
* Left out of `hosts.toml`, mise is **probed once per host per process** and the answer is cached **including
  "no mise"**, because a host without it must pay one round trip for that fact and not one per command. A
  probe that did not *answer* is not cached. `mise = false` turns the wrapper off; `path` is the escape
  hatch.
* `mise exec` **may install a pinned tool on its first use** - network traffic on the remote machine, and the
  one thing here that reaches the network.

`hosts {probe: true}` reports the mise version and `mise ls --current` in the host's root **instead of** *cargo
on PATH* - on a host with mise that question has no meaning - and falls back to `PATH` without it.

The same round trip counts the host's **firecode taps** (`/sys/class/net/fccode*`, and which of them carry a
guest) and reports them as a `vm slots:` line: `8, 6 free`, `8, none free - 8 hold a guest`, or `none - no tap
was ever made here`. That is the fact a start needs before it commits to a two-minute boot, and the placement
service carries it into the snapshot as `vm_free` (the same read, without ssh, for this box: `crates/tools/src/firecode/taps.rs`).
A machine with no `/sys/class/net` - a Mac - answers no tap line, and **silence is not zero taps**: an unread
fact moves nothing and refuses nothing.

## The build cache: one compile cache and one cargo home per machine

A session placed on a host gets a private `$HOME` there, so `cargo` finds no `~/.cargo/config.toml` of the
operator's and no wrapper it names: every package placed there compiles the whole workspace **cold**, and two
in parallel push a 24-core box to load 36. `rustc_wrapper` names that machine's wrapper (an sccache shim),
and every command of the session - a `bash` call, a job's launcher, a confined spawn - carries
`RUSTC_WRAPPER=<that path>`. Local sessions are untouched: they read this box's own `~/.cargo/config.toml`.

* **Asked once, at placement, and never assumed.** One round trip at `place` asks the host whether the
  wrapper is an executable file, whether `sccache_dir` is a directory there, and whether `cargo_home` is a
  directory it can write (`readlink -f`, because a bind has to land where the writes go). Nothing is asked
  when none of the three keys is set, and such a host behaves exactly as it did.
* **A wrapper that is configured and missing is SKIPPED, with one note per session.** Not a fallback of the
  wrapper's own: cargo refuses a `RUSTC_WRAPPER` that names nothing (`could not execute process … (never
  executed)`), so a stale line in `hosts.toml` would break every build on that host. The placement instead
  leaves the variable unset and says so on its notes, which reach the head once:

      `rustc_wrapper = "…"` in hosts.toml is not an executable file on xmg — it is not set there,
      so every build on that machine compiles the tree cold

  The same rule covers a wrapper that is there and a cache that is not: no `SCCACHE_DIR`, no bind, one note.
* **A boundary with no network skips it too, and for a different reason.** A view whose session has no
  egress runs under `--unshare-net`, so it has a network namespace of its own with its own loopback. An
  sccache client is a client of a **loopback socket**: a server that cannot start there fails the compile
  rather than caching it (sccache reports `Server startup failed` and exits non-zero, and the wrapper's own
  `exec` has already handed over). So a session that IS measured a boundary and has no network gets no
  `RUSTC_WRAPPER`, one note saying which of the two it was, and cold builds - which is exactly what it had
  before the key existed. A session with egress, and an unconfined one, both get the cache.
* **The confinement is widened by exactly what the keys name, and nothing else.** A confined remote view
  holds the checkout, the system roots and the toolchain read-only, `$HOME` as the session's own, and the
  operator's grants. The wrapper's own directory is added **read-only** (redundant when it is inside the
  toolchain grants, `-try` so a missing one is skipped), and so is the `sccache` program's when it is not in
  that same directory, and `sccache_dir` and `cargo_home` are the
  **read-write** grants: a cache or a registry nobody can write is a build that falls back anyway.
  `SCCACHE_DIR` and `CARGO_HOME` are exported with the resolved path, so a wrapper that reads its cache from
  the environment and one that bakes it in agree with the view. Both binds are `-try`, so a directory that
  vanished between the probe and the argv does not fail the open.
* **A note says it worked**, once, in the same place:

      builds on xmg share one compile cache: `/home/dead/.cargo/bin/sccache-rustc` writing
      `/home/dead/.cache/sccache`

* **On a host with `stable_paths`, the client is the `sccache` program, not the wrapper, and the session
  gets a port of its own.** The wrapper is still what proves the machine has a cache - its path is what
  the placement resolves, and its directory is what the view grants - but a script may pin a port, and a
  pinned port is one server for every session, outside every view. Where no `sccache` program is found
  beside it, the wrapper is withheld with a note and builds there compile cold. See
  [fixed paths](#fixed-paths-so-two-sessions-can-share-a-build-cache-stable_paths).

A wrapper that decides for itself to fall back - its own `sccache` binary missing, or its cache unwritable -
`exec`s the compiler and says nothing: the build still works, it is just cold. That check is the wrapper's,
and this side does not duplicate it; `rustc_wrapper` only answers *is the wrapper file there at all*.

### The shared cargo home: one registry per machine, and the cache that depends on it

A wrapper alone does not make a session's build hit: sccache hashes the compiler's whole invocation, and a
crate's **source file** is one of the things in it. With `CARGO_HOME` unset, every session gets its own
`$HOME/.cargo/registry/src/<registry>/<crate>-<version>/`, so the same dependency is a different input in
each of them. For one small crate on `serde_json`'s five registry crates, two builds at two
different paths, one shared `CARGO_HOME` and one target-directory spelling, hit the cache for **all five
dependencies** (5 hits, 0 dependency misses); with a cargo home each they hit **nothing** (0 hits, 10
misses).

The registry is not the only input. `--out-dir`, `-L dependency=` and every `--extern <name>=<path>` name
the **target directory**, so two builds whose target directories are at different paths miss whatever else
they share - measured as 0 hits with one shared `CARGO_HOME` and a target directory each, which is what two
sessions have, because a placement builds in its own checkout. What this key buys is the registry: one
fetch per machine instead of one per session, and the source path out of the way. A compile cache shared
between the sessions of one repository would additionally need their target directories to agree, and the
placement does not share those on purpose - see below.

`cargo_home` names the machine's cargo home - `~/.cargo` by every convention - and every session placed
there shares it: `CARGO_HOME` is on every command, resolved by the host's own `readlink -f`, and the view
holds it **read-write** so `registry/` and `git/` are fetched once and read by everyone. That last part is
the interesting half: `~/.cargo` is already a **read-only toolchain grant** in every confined view, and this
is the one grant that upgrades it rather than being skipped as a duplicate. The wrapper's own directory is
still bound read-only *after* it, so a wrapper inside the shared home is a file a session may read and not
replace.

* **Concurrent `cargo` processes may share one `CARGO_HOME`.** This is cargo's own supported arrangement: it
takes an exclusive lock on `$CARGO_HOME/.package-cache` for as long as it is touching the cache, so two
sessions fetching at once queue and one of them does the fetch. Nothing here has to coordinate.
* **The target directory is NOT shared**, and must not be: cargo locks it for the length of a build, so
  two sessions would serialise on each other, and two builds of one package with different flags thrash
  each other's fingerprints in it. Each session keeps its own checkout and so its own target; what is
  shared is the registry, and the compile cache, which is read-through.
* **Asked once, at placement, with the wrapper.** One round trip asks `[ -d ]`, `[ -w ]` and `readlink -f`
  on it, as the user ssh logs in as. A path the machine has not got, a path that user cannot write, or a path
  inside `<root>/.letibot-home/` is skipped with one note per session:

      `cargo_home` on xmg is not writable by the user ssh logs in as: a fetch could not land there,
      so every session keeps a cargo home of its own

  The last rule is the owner homes: every session there has its `$HOME` to itself, so a cargo home inside one
  is nobody's shared cache - and it would be counted and cleaned as that session's own data, which is the
  next rule.
* **It is never a session's own data.** An owner's home is swept of what a build regenerates - `target`,
  `target-<pkg>`, `build`, `tmp`, `.cache` - and nothing else in it is touched (`owner.json` stays, which is
  what keeps the leftovers attributable). `lifecycle::remote::removable_shape` refuses any path that is not an
  owner home, a jobs ledger or a fanout dir, and `remote::is_shared` refuses the three paths this file declares
  by name: `cargo_home`, `sccache_dir` and the wrapper's own directory. A shared `~/.cargo` is none of the
  shapes, and the placement writes no holding row for it, so the disk plan does not count it and no pass can
  remove it.
* **It survives a boundary with no network**, unlike the wrapper: a registry already fetched is exactly what
  a session with no egress needs, and reading it wants no socket. Only `RUSTC_WRAPPER` and `SCCACHE_DIR` are
  withheld there.

## What a placement leaves behind, and when it goes

A placement's bytes are in three places on that machine: the **owner home** `<root>/.letibot-home/<short>/`
(its `$HOME`, its `/tmp`, its build directory), the **jobs ledger** `<root>/.letibot-jobs/<short>/`, and the
**checkout** `<root>/<repo>/<short>/`. The mirror `<root>/<repo>.git` is shared by every session on the
repository and is never removed.

**What a build regenerates goes, and nothing else does.** `target`, `target-<pkg>` (the operator's own
`CARGO_TARGET_DIR=$HOME/target-<pkg>`), `build`, `tmp` and `.cache` inside the home are
`lifecycle::remote::REGENERABLE`. `owner.json` stays, so whatever is left in a home is still attributable to an owner,
and a name a pass does not recognise is never touched.

It goes at two moments, and the second is the one that catches a settle that never arrived:

* **The settle** - a close, or a `leticollect` for a session stopped without one: after its branch comes
  home, the same pass frees the build output. A close gives it five minutes; a target too large for that is
  finished by the next reaper pass, which has thirty. The daemon's last act fetches the branch only: a
  shutdown must not spend minutes removing a tree.
* **The host's own pass**, when the lease is `idle_ttl + 1 h` old - the home box stopped renewing it, because
  it is gone, asleep, or never learnt the session ended. That pass also bundles the checkout's work into
  `<root>/.letibot-archive/<owner>.bundle`, which the home box fetches into
  `refs/letibot/archive/<owner>/remote/` on its next pass, and it frees the checkout only when that bundle was
  written.

**The checkout's rule is the branch, not the tree alone.** It is removed only when all three hold, and each is
checked on that machine, by looking:

1. a bundle of it was written in this pass, or `<root>`'s branch is home here as `remote/<host>/<id>`;
2. `git status --porcelain` in it is empty - an untracked file is not in a bundle, so `clean` means clean;
3. every other branch of it has no commit the placement's branch (`remote/<short>`) lacks - the same question
   `Home::strays` asks before it fetches them home.

Then, and only then: `git worktree prune` in the mirror and the mirror's `remote/<short>` is deleted, because a
re-placement of the same session creates the checkout and the branch afresh from a new bundle. Any doubt keeps
the tree and says which of the three failed: **a merged and clean checkout is still kept while its branch is
not home**, and uncommitted work is never traded for bytes. That is why the checkout is not needed for
`letibot gc --restore` - what restore reads is `refs/letibot/archive/<owner>/…` in *this* box's repository.

**What no home and no row explains is found by listing the root, not by reading a stamp.** `owner.json` is what
names an owner home, so a checkout whose home was removed by hand (or by a build that removed whole homes), and a
checkout made before the owner scheme, are named by nothing at all, and neither are the `fanout-call_*` dirs beside them.
The host's own pass therefore lists every directory at the root too - `<root>/<repo>/<short>` (a `.git` in it) and
`<root>/fanout-<call>` - and never a mirror (`*.git`), the merge gate's own `<root>/gate/`, an `askpass` helper or
a hidden directory.

Such a directory is reaped only under both of two rules, and both are read on that machine: **no process's cwd is
inside it** (one `/proc/*/cwd` scan for the whole pass, compared against the directory and its resolved path), and
**nothing has written it for `idle_ttl + 1 h`** (`stat` against that host's own `date`, never this box's clock). A
directory whose own mtime cannot be read is kept. Then a fanout work dir goes whole - it is where its branches
ran, not what they made - while a checkout loses only `target`, `target-*`, `build`, `tmp` and `.cache`:
**its sources stay**. The checkout itself goes only under the rule above, which needs a store row to prove the
branch home; with no row naming it, the tree stays and the pass says so on the spot. Nothing a holding row already
records is looked at twice - that directory is its owner's business, and the owner's rule is the one above.

The whole set is one ssh call, and a call is one command line: Linux caps a single argument at 128 KiB, so the
script stops inside 96 KiB and the rest of the directories wait for the next pass (the pass says how many).

**What the operator sees.** The plan (`letibot gc`) lists a settled owner's remote holdings with the size the
last pass measured and a verdict naming the machine, so the bytes are in somebody's list before anything is
removed; a live owner's rows are kept whatever their size. `letibot gc --now` prints one line per freed
path (`s-… target on xmg remove — a build regenerates it, and nothing in it is work (549G)`), and the
pass's summary counts it in `freed`. The journal keeps every one of them, with the bytes.

A directory no row records has no owner to name its line after, so its own name stands in that place
(`08150654 target on xmg remove — no owner home on that host names it (276G)`); that is what a search of the
journal finds it by, and it is not a session id.

## The supervisor, and work across hosts

**Any process letibot starts is supervised**: a foreground `bash` call and a background job, an operator `!`
run, the merge gate's steps, a reviewer's or a subagent's commands, an LSP server, a firecode VM, a fanout
branch, a scenario role; local or remote. Each is a **record in the store** (`process`, schema 34): id,
owning session, host, process group, role, command, deadline, readiness check, state, and the RPC record of
its last check. The store is the truth, so `recover()` is `tick()`: `Harness::open` adopts this session's open
records and re-arms the watcher, and `jobs`, `job_output`, `job_kill` and `job_wait` work unchanged after a
restart.

* **Six states, and the last three are not interchangeable**: `starting | running | done | stopped | dead |
  lost`. `dead` is *gone with no exit recorded* and is deliberately not `done 0`; `lost` is *the host did not
  answer* and the job may still be running, which is why it is retried.
* **One check per host per tick, never one per job**: locally one pass over `/proc`, remotely one script over
  one connection reporting every job directory on that host.
* **A deadline is a wall clock, not a duration**, because the thread that armed it may not be the one that
  enforces it. `TERM`, a second, `KILL`, and the **group only when the record says the pid leads one**; a kill
  that could not be delivered leaves the record `lost`, so a teardown never reports work ended that it never
  reached.
* **Teardown follows ownership**: a session closing kills every open record it owns on every host, and the
  daemon's stop is every session closing. A **turn ending** is not a teardown - that is what `background:
  true` means - and neither is an interrupt.
* **A moved session does not take its records**: `store::transfer` does not carry `process`, because a record
  is a pid on ONE host. **A pid is never compared alone**: the identity is `start:<n>` here and `cmd:<the
  command>` on a host.

### `fanout` and `scenario`

Both are clients of the supervisor: a leg is spawned through that host's own process host, so the launcher,
the `setsid` group, the pid file, the exit file and the group kill are the same code. Each start is also
written to `process` through `fleet::ProcessBook`, because a branch is a job of a host the session is merely
reaching.

**`fanout`** - the same work on many hosts, separately (map), with the answer as the reduce:
`{hosts: [names] | {name: command}, command?, deadline_s?, cwd?, lease?, background?}`. One leg per host; the
list form takes the shared command, the object form a per-host one; `local` needs no ssh.

* Three fates that never collapse: `exited N · 1.2s · tail: …`, `stopped · the deadline passed`, `never ran
  — <why>`. A non-zero exit is a **row's** business, not the call's, so four hosts out of five still report;
  a leg with no result is a row saying it never ran, so an omitted cell is unspellable.
* `deadline_s` is enforced twice on purpose: this loop kills a leg that outlived it, and the **record** carries
  the same instant so a daemon that outlives the call still ends it. A BLOCKING call defaults it to 600 s
  (ceiling 3600); a `background: true` fanout is a job and has **no default deadline at all**, because ten
  minutes is nothing next to a fuzz campaign or a cold build.
* **`background: true` returns ONE handle at once**: the branches start in the call, the waiting does not, and
  a thread of the fanout's own is the only writer of a row. `job_output` mid-run reads an append-only journal,
  and the **settlement carries the table**, cut at 24 lines. A restart loses the parent's settlement (the
  table is in memory) but not the branches.

**`scenario`** - work on several hosts together: `{roles: {name: {host, command, ready?, after?,
deadline_s?, ready_deadline_s?, cwd?}}, run?, deadline_s?}`.

* Three readiness checks, on the role's own host: `{port: N}` (a TCP connect there), `{log: "<regex>"}` over
  that role's own output, `{check: "<cmd>"}` as a short job whose exit 0 is the answer. Each has its own
  deadline (default 30 s), and a role that has already died is known not to be becoming ready.
* `after` is a dependency, not a sequence: a role starts when the roles it names are READY. Kahn's order, one
  role at a time, ties in the caller's order. A cycle, an `after` naming no role, and a role called `run` are
  refused **before anything starts**. `${role.host}` and `${role.port}` are substituted into a role's command
  and the run's; `port` exists only for a role declaring `ready: {port: N}`, and asking for one a `log` or
  `check` role does not have is refused rather than spliced as empty.
* The teardown is not optional and is one place: after the run, after a role that never came up, after a role
  that could not start, and on any early refusal. Every started role is stopped on its own host in reverse
  start order. An interrupt is the supervisor's: the roles are `process` records owned by the session.

## Leases on a shared host (RH9)

A shared host also runs the owner's work, and two sessions that both want port 5432 collide. A **lease** is a
block of a host's ports one session holds and nobody else can be given, the prefix its containers are named
under, and a teardown that removes exactly those.

```text
crates/tokencore/src/store/leases.rs   `host_lease` (schema 35), the row, and `pick`
crates/tools/src/lease.rs              the engine: the census, the block, the teardown
crates/harnessd/src/leases.rs          the daemon's half: StoreLeases, release_session, the reaper
```

* **A lease is a row**, `(35, Arm::Additive)` in `READER_ARMS`, so an older binary keeps serving a store a
  newer one migrated. **A released lease is not deleted**: *this session held 61000–61015 on lab2x1 for four
  minutes* is what a person reads when asking why a port was busy, and it is the only record that tells *held
  by a session that is gone* from *never held*.
* **`BEGIN IMMEDIATE` is the per-host lock, and the only one that spans processes** - two daemons share one
  `sessions.db`, so a mutex in a tool would serialise half the callers. The census is taken *before* the
  transaction, because a probe over ssh inside the write lock would hold every other lease.
* **The block starts above the host's own ephemeral range**, read there
  (`/proc/sys/net/ipv4/ip_local_port_range`, or the `sysctl` pair on a Mac): a port inside it is one the
  kernel hands to somebody else's outgoing connection. A host that will not say its range is a refusal.
* **A port somebody is listening on is skipped, whole**: one read-only round trip runs `ss -ltnH` (or
  `netstat -ltn`). A run that touches a busy port is stepped over rather than trimmed, because a block is
  contiguous and a service that takes four wants `first + 3`.
* **The prefix carries the lease's number** - `letibot-<host>-<session>-<id>`, or `letibot-<session>-<id>`
  here - so two blocks on one host from one session cannot share one.
* **What a lease is not**: a kernel cannot be asked to keep a port free. The block guarantees that no other
  session of letibot's took it and that nothing was listening when it was taken.

The tools take from it, and never pick: **`scenario`'s `ready: {"port": "lease"}`** is a port from the
session's block on the role's own host, assigned before anything is started, one allocation per host, so
every `${role.port}` resolves to a number the block owns (an explicit `{port: 5432}` still works); and
**`fanout`'s `lease: true | N`** is a block per branch on that branch's host, travelling to the command as
`LETIBOT_LEASE_PORT_FIRST`, `…_PORT_LAST`, `…_PORTS` and `…_PREFIX`, because a fanout's branches are all
planned before any block exists - a branch that could not get one is a row saying so
(`LETIBOT_LEASE_REFUSED`), not a failure of the call.

**Exact teardown.** `Blocks::release` is one act, called from four places - a scenario's end, a fanout's end,
a session's close, and the reaper:

1. **What is there** - one `docker ps -a --format '{{.Names}}'` and one `docker compose ls`. A host with no
   `docker` is a sentence, not a failure.
2. **What is mine** - names that **start with** the prefix, and the compose project that **is** it.
   `starts_with` and not `contains`, because two sessions' prefixes share a head.
3. **What is not** - every name about to be removed is checked against the host's `never_touch` first, and a
   name that matches **is left alone and the refusal names the pattern**. The prefix says *what is mine*; the
   operator's list says *what is not*; the list wins.
4. **What is gone** - `docker rm -f` for the containers, `docker compose -p <prefix> down` for the project,
   every argument single-quoted.
5. **And only then the row goes back**: a release first would leave a lease nobody holds whose containers are
   still up.

**`never_touch` is a case-insensitive SUBSTRING**, and that is the safe direction rather than the lazy one:
the operator declared the workload (`pgfuzz`, `etcd`) and not its spelling, and a rule that missed
`etcd-fuzz-0` because the line said `etcd` would fail silently - the thing is stopped and nobody is told. A
rule that is too broad refuses a teardown the session could have had, and says which pattern refused it.
`remote::never_touch_hit` is the one copy of the rule, read by three lists: a host's, this box's, and the
lease teardown's.

**The supervisor asks it before every signal.** `Supervisor::may_touch` is the door the deadline kill and
`teardown_session` both go through: a matching record is not signalled, stays **`lost`** (nothing was ended,
so nothing may say `stopped`) with `check_how` `refused`. A record with no host is checked against this box's
`[local]` list.

**Two moments a lease goes back, and one that is not one**: a session closing, after its processes are ended;
and the owner being **seen** gone, which is the supervisor's tick and the half a hard-killed daemon leaves
behind. **A restart is not an owner being gone**, and the difference is `leases::GRACE_MS` (60 s): a daemon
that has just come up holds no session for its first second, so a reaper that asked *is this session in the
registry* would release every block on the box at each restart.

## The merge gate on a declared host

```toml
[queue]
gate_host = "lab2x1"      # a [host.…] from ~/.config/letibot/hosts.toml; empty is this machine
```

or `--gate-host lab2x1` on the daemon's command line, which wins over the file, and `--gate-host local` puts
it back here for one invocation. **Empty is the default and is the local gate byte for byte**: `LocalGate`
with nothing set is `run_with_memory`, in this machine's own cgroup, under `[memory] gate`. The value is read
once at daemon start and handed to the queue through `mergequeue::gate::set_gate_host`, because the queue
builds **one** runner for the whole daemon - so `LocalGate::run` is the dispatch: nothing set is the local
run, a name is `HostGate`. The row's green line reads `` `main` is green at 0f2d9550 (lab2x1 gate) ``. A
daemon seated above several repositories reads the workspace's own `leticode.toml`, as it does for
`[queue] reviewers`.

**The merge stays here.** The host runs `sh -c <step>` in a copy of the landing worktree; the target branch
moves by a compare-and-swap on this box's `refs/heads/<target>`, and nothing in the host path runs a `git`
that writes anywhere but its own copy.

Two transports, and the second is not optional:

* **`rsync -a --delete`**, over the host's declared key and root, into `<host root>/gate/<repo>-<hex>/tree`. A
  landing worktree is not only its commit: `[queue] gate_carry` copies gitignored inputs into it (`images/`,
  `vendor/` - a firecode VM's kernel and rootfs), and those are in no commit. `--delete` so a file the branch
  removed is gone there too; the repository's own directory and `target` are excluded.
* **A `git` bundle**, because rsync cannot carry a repository: a landing worktree's metadata is a file
  pointing at `<repo>/.git/worktrees/<name>`, which means nothing on another machine - and the gate's first
  step is `sh scripts/check-fmt.sh main`, which runs `git diff main HEAD`. So the tip and the target branch go
  over as a bundle and the rsync'd tree lands on top. It is incremental and its own refs (`refs/gate`,
  `refs/heads`) are the record, and what to fetch is read back with `git bundle list-heads` rather than
  assumed: a thin bundle whose prerequisite already covers a branch **drops that ref**.

**`CARGO_TARGET_DIR` is `<gate dir>/target`** - outside the rsync'd tree and outside the worktree, so neither
`--delete` nor `git clean -fd` can take it. A cold gate on a host is worse than a local one, which is why the
directory is per-repository and permanent. **The gate says where the time went, on its first row**:

```text
[gate on lab2x1: the repository 1.28 s, the checkout 0.15 s, the tree 0.14 s — 1.42 s of transport
 out of the gate's 30 min; build cache COLD — this gate made it, so the first step below pays for
 the whole dependency tree; 209.7 GiB free on that filesystem]
```

So what a cold host gate costs is COMPILATION; `COLD` is asked of the host *before* the gate's own `mkdir`
touches `target/`, so it says whether THIS gate makes the cache, and the transport is a couple of seconds.

**Two clocks, and they are not the same number.** The step's is `[queue]`'s `gate_deadline`, thirty minutes
unless set, and it is the only thing that may end a step. One poll's is `POLL_BOUND`, ten seconds: it asks
*can this machine fork a shell and answer*, and on a box whose own build holds every core the answer can take
many seconds. So **a poll that is not answered is asked again, not a verdict**: the question is idempotent
(`tail -c +<offset>`), a miss says *the machine was busy*, and only the step's own deadline - or a poll that
reaches no machine at all - may end a step. The bound is inside the tick's window on purpose: a poll still in
flight is a daemon that is here, and one that outlived 4 ticks of 5 s would be read by the step's watchdog as
a dead daemon.

**A gate that could not run is not a verdict about the code.** `GateVerdict::Infra` - a host that did not
answer, a key that is not installed, a tree that would not arrive - writes the target back to **`gating`**
with the sentence that stopped it, and the tip is gated again after a minute (`UNJUDGED_RETRY_MS`). It is
*not* `blocked`: `blocked` is for a tip nobody can judge at all (no declared `Merge gate`, a landing tree that
cannot be made) and it stops both queues. A branch whose own landing gate could not run goes back in line the
same way, so a host that is down costs the queue a minute per attempt rather than a `/queue restart`. The one
`Infra` that stays `blocked` is a step killed at the gate's memory cap, because that step RAN.

Each step is started **detached, under `setsid`, with a pid file and a beat file**, and polled once every 5 s:
one round trip answers both *how is it* and *what has it written since*, so the log arrives at the same local
path the local gate writes (`$TMPDIR/letibot-gate/…`). That round trip is also the POKE: the poll bumps a
counter in the step's beat file before it answers, and the step's own launcher holds a watchdog that ends the
step's whole process group (`kill -TERM 0`, five seconds, `kill -KILL 0`) after 4 unpoked ticks - 20 s. However
this daemon goes - a stop, a crash, `SIGKILL`, a box that slept - the step ends itself, and nothing is left on
that machine for the next daemon; there is no record and no reaper (`mergequeue/gate_tick.rs`). At the deadline,
on the daemon's stop, or when the lease goes, the far side's whole process group gets `SIGTERM`, five seconds,
then `SIGKILL`; a far-side `timeout` is deliberately NOT used, because its exit status would be one more number
to tell apart from the step's own.

**A shell reports *my child was killed by signal n* as `128 + n`**, and a `137` read as a code would make a
step killed by `SIGKILL` a RED branch instead of an unjudged one, so `exit_of` decodes 129-192 as signals.
And **the row says its memory was not measured** - `[gate memory: not measured — the step ran on lab2x1,
where this daemon has no cgroup of its own]` - which the model's copy drops like any other quiet line.

### The demand a step makes of the machine

`LETIBOT_REQUIRE_APPARATUS=1` is **the project's** demand and not the gate's: this repository's `AGENTS.md`
writes it on step 3 so a test that skips cannot read as a pass. The gate's job is to run the step as the
project wrote it - but *which machine* runs it is the gate's, and a demand a machine cannot meet has to be
**met or blocked**, never turned into a verdict about a branch. A skip is not a pass.

A gate step runs in the ssh session's cgroup, which the user may not write (`writable=no`), so
`Cgroup2::probe`'s `mkdir` fails - while `systemd-run --user --scope -p Delegate=yes` answers 0 there. The
machine was not missing a delegation: **the step was not in a scope of its own.**

One call before the steps, and only when a step carries the prefix: an EXPERIMENT, not an inspection - it
makes a directory in its own cgroup and removes it, then tries the same inside the delegated scope.

| the host answers | what the gate does |
|---|---|
| `cgroup=here`, `bwrap=yes`, `manager=yes`, `vocab=yes` | nothing - the steps run byte for byte as the project wrote them |
| `cgroup=own-scope` | starts each step that carries the demand inside a transient delegated scope, and **keeps the demand** |
| anything missing | runs nothing from **that step** on: the step is `not_run` and the verdict is `GateVerdict::Infra` (unjudged, Blocked) |

The manager is the user manager, asked with `systemd-run --user --scope --quiet -- true`: a box with
none blocks the demanding step by name instead of failing every test that reaches the user scope bus.
The vocabulary is the two model GGUFs the tests load (the caller's `LETIBOT_VOCAB_GGUF` and
`LETIBOT_GLM_GGUF` when set, else the files under the host's HOME), each checked for every shard
of a split model: a shard 1 whose other shards are absent blocks the step by name rather than
failing a hundred tests that load it.
A step gets a runtime dir of its own under `/tmp` (`mktemp -d`), with the host's
`$XDG_RUNTIME_DIR/systemd/private` linked into it and no session bus - the same shape
`scripts/gate-env.sh` gives a local step, so the manager answers and the operator's own sockets in
the real runtime dir stay out of reach. Its `TMPDIR` is kept short (7 bytes at most, else `/tmp`) because tests
derive AF_UNIX paths from it and the host's login-shell `TMPDIR` can push `-peer.sock` past `sun_path`. The apparatus variables
take the caller's value when it names one, as `gate-env.sh` does, and the box's file only when the
value is unset and the file exists.

The wrap is `( exec systemd-run --user --scope -p Delegate=yes -p CPUWeight=20 -p IOWeight=20 --quiet --
bash -c '<step>' )` inside the launcher's subshell: `systemd-run --scope` execs the command in place and answers
with its exit status, so the pid file, the group kill and `$?` mean what they meant before. The launcher is
started `nice -n 10` and the scope is given a fifth of systemd's default CPU and IO weight, so a gate uses the
host's idle cores and yields them the moment a session on that host wants one - a gate here once took a 32-core
box to load 140. A probe that cannot answer changes **nothing**,
because reading a failed probe as *absent* would block a machine that has everything. A wrapped step is said on
the first row, in the gate's own words, so no classifier reads it (`setup::step_words` drops it).

**The net under it: a refusal is not a verdict.** On this machine's gate, a step that failed and whose
**every panic is a `LETIBOT_REQUIRE_APPARATUS` refusal** is `RedCause::ApparatusAbsent`: the row is `not_run`
and the verdict is `GateVerdict::Infra`, never `red`. Refusals are counted from the file the gate names in
`LETIBOT_APPARATUS_REFUSALS`, which `apparatus::present` appends to, never from the output's words: a failing
test that quotes the refusal stays red. One genuine failure among sixteen refusals leaves a panic with no
refusal behind it, and the step stays red. A host step's refusals file is read back from the host
after a failed step, so a refusal there is unjudged too.

**On a machine where that call fails**, give it systemd's own delegation, then log out and in so the user
manager restarts:

```sh
sudo install -d /etc/systemd/system/user@.service.d
printf '[Service]\nDelegate=yes\n' | sudo tee /etc/systemd/system/user@.service.d/delegate.conf
sudo systemctl daemon-reload   # then log out and in, so the user manager is restarted
```

`cgroup.subtree_control` by hand is not an option: it cannot be written on a cgroup that holds processes of
its own, which a login session's scope does.

**Trying it by hand**, with no store, no lease and no queue:

```sh
cargo run --offline -p letibot-harnessd --example gate_on_host -- \
    lab2x1 ~/.local/share/letibot/landing/letibot-0123abcd
```

It runs that tree's own `## Merge gate` on that host and prints one line per step with its outcome and
milliseconds; a trailing list of commands replaces the steps.

**What this does not do.** The host's `[memory] gate` is not applied: a step there is bounded by the host's own
memory and by nothing of ours, because the cgroup it would write is the host's (a step that demands the
apparatus *is* started in a delegated scope, but that scope exists for the apparatus and no cap is put on it).
`gate_carry` is re-sent on every run - rsync is incremental, so an unchanged file costs a stat, but a project
carrying a gigabyte of images pays the check each time. And **a gate host is a daemon-wide setting**: a daemon
serving repositories that want different machines needs two daemons.

## Migrating a session: `letibot --migrate` (RH4)

A host placement moves a session's **tools** and leaves the daemon here; `--migrate` moves the daemon, and
`local` is an endpoint like any other:

```text
letibot --migrate SESSION --to lab2x1     laptop  -> lab2x1
letibot --migrate SESSION --to local      lab2x1  -> laptop
letibot --migrate SESSION --to lubuntu1   lab2x1  -> lubuntu1   (relayed through here)
letibot --migrate SESSION --to arangodb1 --tree there   a folder already on that box
```

Four things move: **the session** (the store's rows through `store::transfer`, carried and read in with the
same hash-chain check a resume makes), **the workspace** (one of three ways, below), **the daemon**
(`harnessd --session ID` on the destination, on the build the host already has when it is this one and otherwise
built there from a bundle of this tree; `--build-timeout SECS` for a slow machine), and **the socket**
(`ssh -N -L <local>:<remote>`, recorded beside the launcher's own daemon records so a head finds it where it finds
any daemon).

**The rows land in the destination box's own store**, which is its data directory - `~/.local/share/letibot`, or whatever
`XDG_DATA_HOME` says there - and not in a file inside the migration root. That is the store its `harnessd --store DIR`
opens (crates/harnessd/src/config.rs `store_at`), the one its launcher and `letibot --session ID` read; a single
`sessions.db` beside the root is invisible to all three, so a session moved there arrived unopenable (mac1 #4664).
The path is asked of the host in one read-only round trip, because `~` and `XDG_DATA_HOME` belong to the shell the ssh
command lands in and not to the box the verb runs on. A READ looks in `{root}/.letibot/sessions.db` as well, second:
a session an older build parked there still has to be able to come home. A box whose ONLY store is a legacy
`sessions.db` is refused rather than migrated into it - the move does not rewrite that file's schema - and the refusal
names the file and the column it lacks.

**The workspace goes one of three ways**, because not every workspace is a repository. `--tree git` bundles the
source HEAD and checks it out on the far side onto `remote/<short id>`, carrying nothing uncommitted - the default
for a repository, and the only way that can say *this is exactly that commit*. `--tree rsync` copies the folder
itself with `rsync -a`, riding the connection's own ssh (the host table's key, flags and control socket), and
leaves out `target/` and whatever the folder's own `.letibotignore` names; it is the default for a folder with no
`.git`, which is a 3 GB data workspace rather than a checkout, and a host-to-host copy of one is relayed through
here in two hops for the same reason the rows are. `--tree there` copies **nothing** and checks that the folder is
already on that box - which is how an operator who keeps one folder at one path on two machines moves a session
for the cost of the rows. The destination is `--host-path DIR`, defaulting to the same absolute path the source
has (and, coming home, to the folder this session's row names here); the moved session's workspace row is
rewritten to it, and a folder move has no branch to record. A move **back** of an `rsync`/`there` workspace
copies nothing by default - this box's folder is the one it never lost, and overwriting it with the remote's bytes
would be the verb's choice, not the operator's - so the move says so and offers `--tree rsync`. The way is chosen
and checked **before** the session is stopped: a move that cannot place the workspace, or that finds no `rsync` on
a box the copy would touch, refuses with the session still running.

**Which build runs the session** is asked of the host before a byte moves, in one round trip: the commit of the
build a previous move left in the migration root, and the answer of `$HOME/.local/bin/harnessd --version`, which
names a version and the commit it was built from. Version *and* commit matching is this build: nothing is
bundled, nothing is compiled, and the session runs on the fleet deploy the box already has — the difference
between a move that takes seconds and a cold `cargo build --release` on a machine that was ready. Anything else
builds this tree there, and the reason is printed rather than left to be inferred: another commit, another
version, nothing installed, or a daemon naming no commit — which is every install from before the stamp, and is
not a match because two builds answer its `--version` with the same words. A match against the *installed*
binary is deliberately not written to the root's `build-commit` marker: that file says what a move compiled, and
a fleet upgrade must not be trusted through a marker written before it. **`--src` is asked for only at this
step** - it is the tree a host is *compiled* from, so a host that already runs this build never needs one, and a
box with the installed binary and no checkout is not refused for a flag whose answer would not be used. With no
`--src`, no `$LETIBOT_SRC` and no tree above this binary, the commit is read from this binary's own build stamp for the comparison, and the refusal to build names `--src` as the missing thing.

Exactly one copy is live, and the marker says which: a move marks the source `session.lives_on` rather than
deleting it, so `--sessions` says *lives on lab2x1 since …*. The local store is the index of record, which is
what makes `lab2x1 -> lubuntu1` possible at all. Step one is quiesce: attach to the session's daemon and wait
until its activity is quiet. A session stopped on a **card** is refused rather than waited out, because the
only thing that would clear it is a person. Then the source is shut - a **host's** daemon serves exactly this
session and is stopped, a **local** one serves the operator's other conversations and only this session is
closed - and host to host is relayed through this box so both ends get the same verification.

## What is not built

* **No per-host trust.** Every card is the session's own, and a fanout's card names the hosts because its
  arguments do.
* **No matrix runner.** `fanout` is the shape capacity placement, interleaved repetitions, resume from a plan
  file and a merged result set would grow from. `hosts {probe}` reports the spare cores (`cores − load −
  reserve`) they would place by; nothing places by them yet.
* **No subnet lease.** A docker network's address pool is not something this build reads or reserves.
* **No `remote_sync` verb**: the branch comes back when the session ends (`ExecBackend::close`), and what
  that close frees on the machine is the build's output plus - when the branch is home and the tree is
  clean - the checkout (see *What a placement leaves behind, and when it goes*).
* **`MaxSessions` is not raised, and letibot does not read it.** The client bound is 8, safe for the default of
  10; an `sshd` below that still refuses, and the refusal is a retried transport failure. A per-daemon master
  means each short-lived process dials its own connection: at 50-70 ms each and with `ControlPersist=120`, that
  is the price this shape chose over a cross-process pool.
