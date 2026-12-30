# Check-run ownership

A package asked the host door twice to `kill -9` and `rm -rf` another seat's `rcheck-iso` run on
lab1x2, once labelling it "own run". Both were caught only because a person read the asks. The door
must know who owns a run, whatever the asking model says.

Three parts: a record, a refusal, and a timeout that stops lying.

## 1. The record — `crates/tools/src/runowner.rs`

One JSONL file per box, `$(data)/check-runs.jsonl`, appended by whoever starts a run and read by
every gate on that box. One line per run:

```json
{"run":"1735498800-31224","owner":"s-1798…","boxes":["192.168.1.144","lab1x2"],
 "paths":["~/letibot-check-1735498800-31224",
          "~/target-chk-1735498800-31224",
          "/mnt/nvme8/letibot/target-chk-1735498800-31224"],
 "pids":[31224],"at_ms":1735498800123,"derived":true,
 "command":"~/letibot-build/bin/rcheck-iso.sh …"}
```

Written in `HostProcesses::spawn` — the one place a process actually starts, so `bash`, the `host`
door, a monitor's command and a fanout branch are all covered by one hook — through
`set_run_owner(session, ledger_file)`, wired per session by the daemon on the backend it places and on
the `host`-door backend alike. A record exists only for a command that **starts** a run:

* a word whose basename is `rcheck-iso.sh` / `rcheck.sh`: with the script's whole usage on the line,
  its second and third positional args name the box (the ip and the host-key alias — both are stored,
  so a later `ssh` under either spelling is the same box). A shorter line has a crate list where the
  address would be, and a run with no machine named in it is a run on this box (`local`);
* a `git` command with an argument containing `letibot-check-<id>` (the red/green recipe that makes
  one checkout per run by hand).

The run id is `RCHECK_ID=<literal>` from the command line, else the id the script mints for itself,
`<spawn epoch>-<pid of the process that became the command>`, recorded with `derived: true`. The
paths are `~/letibot-check-<id>` and `target-chk-<id>` under both `$HOME` and the box's data disk.
Records older than six hours — the age at which `rcheck-iso.sh` itself calls another run's
directories stale — are dropped when the file is written.

## 2. The refusal — `adjudicate.rs`, step 1c

A shell call (`bash` or `host`) whose reading carries a destroy or a signal, aimed at the box a
**live record of another session** belongs to, is refused by the gate with the owner named:
`run 1735498800-31224 belongs to session s-1798…`. Three ways it matches a record:

1. a destroy target whose spelling contains the record's run id;
2. a destroy whose words carry a wildcard over every run's directory (`~/letibot-check-*`,
   `target-chk-*`), which takes a recorded run on that box with it. The wildcards are read from the
   command's own words: layer A hands back an unresolved target for a glob it has not expanded, so
   the reading that is the whole of the danger is the one a target list does not carry;
3. a `kill` naming a pid this box recorded for the run, or a `pkill`/`killall` pattern containing a
   recorded run id.

The refusal sits before the tier ladder, so no mode, no standing grant and no adjudicator reaches
past it; the always-ask list is untouched and stays the second line. `by: boundary:run-owner`.
With no record for that run, the call is judged exactly as it is today.

## 3. The timeout — `builtins/host.rs`, `ExecBackend::run_deferrable`

Today the host door waits 600 s and on that deadline returns `Err(Io("… did not finish inside 600s
and is still running …"))`, which the tool prints as *"`host` could not run a command on this
machine … Nothing was run"* — with the command's captured bytes dropped, and the job sitting in the
turn scope so the end of the turn kills it. That sentence is false twice over and it is what started
the incident.

Now the deadline **promotes** the job to the session scope (`ProcessHost::promote`, the same
mechanism `bash` uses at its own threshold), which is what gives the run an output file, and the call
answers `ToolOutcome::Backgrounded` with the output so far, the job id, the file its output keeps
going to and the bound it met. No "nothing was run": a timeout says the command may still be running.
The bound is `HOST_RUN_BOUND`, named once, and `run_deferrable` has a default that runs to the end: a
backend whose commands are not jobs keeps its behaviour, and a backend with no process host still
says nothing ran, which is true of it.

## What it does not cover

* the ledger is per box: it knows the runs started by daemons on this box, not runs some other box's
  daemon started;
* a derived run id is a claim, exact when the shell exec'd the script (a bare `rcheck-iso …` line);
  wrapped in `cd x && …` or `nice -n 10 …` the pid is the wrapper's and the record will not match —
  the call falls back to today's judgement, and a refusal against a derived record says it was
  inferred;
* a destroy whose target layer A could not resolve (`rm -rf "$D"`) matches nothing, as today;
* pids on a remote box are not known here, so `kill <pid>` over ssh is not matched; a pattern that
  names the run (`pkill -f letibot-check-<id>`) is.

## Tests

`adjudicate/tests/run_owner.rs` — another session's run refused through the host door and through
`bash`, at every point including `allow-all`, the owner admitted, a wildcard refused while another
session's run is live and not refused when none is, another box's record not reached, a recorded pid
refused and an unrecorded one not, and no record meaning no change.
`runowner/tests.rs` — the id and box readings, the derived id, the TTL, the writer, a malformed line,
the box spellings `normalize_box` puts on one name, and the refusal sentence.
`builtins/host/tests.rs` — the deadline answers `Backgrounded`, keeps the output, names the file, says
so when there is no file to name, and still says nothing ran for a backend that cannot start one.
