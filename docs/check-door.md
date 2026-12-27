# `check`: remote checks without the key

A session's boundary refuses to use the check boxes' ssh key, and it is right to: a session that can
read the key can go anywhere the key goes. So the session asks and the daemon runs the check. The key
stays on the daemon's side, and the session gets back a verdict.

```
check {crates: ["letibot-tools", "letibot-harnessd"], box: "lab1x1"}
```

`box` is optional: the configured box with the fewest checks from this daemon, then the first by name.

## What happens

1. **Bundle, inside the boundary.** The session's own backend runs `git bundle create` on `HEAD` and
   `origin/main` (`main` where a VM copy has no remote refs) and reads the file back. A host session, a
   firecode guest and a remote host take the same path, because `ExecBackend::run` and `read` already
   reach all three.
2. **Unpack, outside it.** The daemon fetches the bundle into a new bare repository of its own. It
   never runs git in the session's tree: that tree's config and hooks (`pre-push`, `core.sshCommand`)
   are the session's to write, and git would run them beside the key.
3. **Run the script.** `<script> <repo> <ip> <alias> "<crates>"`, the interface `rcheck-iso.sh` already
   has, in a process group of its own and with a short, fixed environment.
4. **Settle.** The run is one handle in the session's job table (an `Aggregate`, as a background
   `fanout` is). `job_list`, `job_output`, `job_wait` and `job_kill` work on it, and the settlement
   carries the verdict: counts per crate, NEW failing test names, fmt, lock, clippy and the first panic
   lines.

The job exits 0 only when every crate asked for reported a count with no NEW failure, fmt and lock
are clean, clippy has no error (cargo's own warnings are shown and do not count), and the script reached its last line. A missing answer is a failure.

Only commits are checked. A dirty tree is named in the answer and not sent.

## Configuration

In the user's `leticode.toml`, and refused in a project's: a session can write its project's file, and
this table names a program the daemon runs outside every boundary.

```toml
[check]
script = "~/letibot-build/bin/rcheck-iso.sh"
jobs = 8        # RCHECK_JOBS
nice = 10       # RCHECK_NICE

[check.box.lab1x1]
ip = "192.168.1.145"
alias = "lab1x1"   # ssh's HostKeyAlias; the table's name when absent
```

The table is new, so a daemon older than it skips it with one warning and keeps every other setting.
It is read on each call, so a change needs no restart.

## What is refused

- A crate name outside `[A-Za-z0-9_-]`, or one that starts with `-`: the list crosses a remote shell.
- A box the table does not name. An address in the call is not a box.
- A script inside a place this session can write.
- A second check while this session has one running.

## What this does not claim

- The session's code runs on the check box as that box's user, with its network. That is what a check
  is, so the tool declares `Access::Network` and the gate judges it as egress. `"check": "allow"` in
  `permission.json` is the operator's standing yes.
- `job_kill` ends the local half. The remote half ends when its ssh does, so it may run a little longer.
- A daemon restart loses the handle, as with `fanout`.
- "Fewest checks" counts this daemon's own. Other daemons' checks are not seen.
- The panic lines are the ones the script prints: a `panics:` line, then each `panicked at` line with
  the message after it. A script that prints none gives a verdict with none.
