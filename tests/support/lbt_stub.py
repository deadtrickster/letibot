#!/usr/bin/env python3
"""The wait loop every fake daemon in the shell suites shares, and why none of them may leak.

Ten of these were found on lab1x2 on 2026-12-23, four hours to five days old, all of them the
`--deaf` stub a launcher case left behind: the case never reached its own `kill`, the suite's trap
sent SIGTERM to a process that ignores SIGTERM by design, and nothing else was watching. Three
ways out, each covering what the others cannot:

  own group - `own_group()` makes the fake a group of one so the guard (support/leak-guard.sh) can
      SIGKILL the whole of it. SIGTERM is exactly what a deaf fake refuses, and a pid-only kill
      leaves every worker the fake forked.
  LBT_OWNER - the pid of the run that started the fake, polled. A suite killed with SIGKILL has no
      trap left to run, and this is the only thing that reaches a fake then. The OWNER and not the
      parent on purpose: a daemon the launcher detaches legitimately outlives the process that
      forked it, so a getppid() poll would end a fake that is behaving exactly as judged.
  LBT_TTL - a lifetime in seconds, for a fake no run claimed an owner for.

Runnable on its own, for tests/fixture-leak.sh:

    python3 lbt_stub.py [--deaf] [--socket PATH] [--children N]
"""

import os
import signal
import socket
import sys
import threading
import time

TICK = 0.2
DEFAULT_TTL = 600.0


def own_group():
    """Become a process group of one. Called before anything is forked, so it goes with us."""
    try:
        os.setpgrp()
    except OSError:
        pass  # already a leader, or not allowed here: the owner poll and the TTL still hold


def owner_gone():
    """Whether the run that owns this fake is off the process table. Unclaimed is not gone."""
    owner = os.environ.get("LBT_OWNER")
    if not owner:
        return False
    try:
        os.kill(int(owner), 0)
    except ProcessLookupError:
        return True
    except (ValueError, PermissionError):
        return False  # a pid we may not ask about is a pid that is there
    return False


def ttl_seconds():
    try:
        ttl = float(os.environ.get("LBT_TTL") or DEFAULT_TTL)
    except ValueError:
        return DEFAULT_TTL
    return ttl if ttl > 0 else 0.0  # a bound of zero says: never leave on the clock alone


def wait():
    """Block until this fake may go: its owner is gone, or its bounded life is over. This is what
    a fake daemon's last line is, and it joins the group first so a guard can reach the whole of
    it. A worker forked by a fake must call `worker` instead: joining a group of its own there is
    exactly how a guard comes to miss it."""
    own_group()
    _wait_out()


def worker():
    """The same two ways out, in the group the fake that forked this one already joined."""
    _wait_out()


def _wait_out():
    born = time.monotonic()
    ttl = ttl_seconds()
    while True:
        if owner_gone() or (ttl > 0 and time.monotonic() - born >= ttl):
            os._exit(0)
        time.sleep(TICK)


def bind(path):
    """Listen on `path` as a daemon does, so the launcher's liveness poll sees one. The socket is
    RETURNED and the caller has to keep it: one that goes out of scope is closed, and the file it
    bound stays on disk refusing every connection, so the poll says down about a live fake."""
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    s = socket.socket(socket.AF_UNIX)
    s.bind(path)
    s.listen(8)
    return s


def serve(s):
    """A daemon ACCEPTS: liveness here is a connect (`bridge::daemon::is_up`), and a socket nobody
    accepts fills its backlog and then refuses or blocks the next one - which reads as *down* about
    a fake that is up."""
    while True:
        try:
            conn, _ = s.accept()
            conn.close()
        except OSError:
            time.sleep(TICK)  # the socket went; the owner poll and the TTL are still running


def main(argv):
    own_group()  # first, so a worker forked below is already inside the group the guard kills
    if "--deaf" in argv:
        signal.signal(signal.SIGTERM, lambda *_a: None)
    # Held here for the whole life of the fake: `wait` never returns, so this frame is what keeps
    # the listener open.
    listening = None
    if "--socket" in argv:
        listening = bind(argv[argv.index("--socket") + 1])
    kids = []
    if "--children" in argv:
        for _ in range(int(argv[argv.index("--children") + 1])):
            kid = os.fork()
            if kid:
                kids.append(kid)
            else:
                worker()  # a worker: nothing reaches it but the guard's signal to the group
    # Started AFTER the forks: a worker forked with a thread running is a `fork` Python warns
    # about, and that warning on stdout would be a line the cases read as a pid.
    if listening is not None:
        threading.Thread(target=serve, args=(listening,), daemon=True).start()
    for kid in kids:
        print(kid, flush=True)
    wait()


if __name__ == "__main__":
    main(sys.argv[1:])
