"""The stage link outlasts a trainer that waits for rollouts: a recv waits as long as the link timeout says,
and no longer. Two processes on CPU over Gloo.

    python pp_link_timeout.py     (the `train` venv: torch)
"""
import os
import sys
import time

import torch
import torch.multiprocessing as mp

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "scripts", "adapters"))
import pp_stage


def receiver(port, timeout_s, out):
    link = pp_stage.Link(f"127.0.0.1:{port}", 1, "cpu", timeout_s=timeout_s)
    out.put(link.pg.options._timeout.total_seconds())
    t0 = time.monotonic()
    try:
        got = link.recv_obj()
        out.put(("ok", got, time.monotonic() - t0))
    except Exception as e:
        out.put(("error", type(e).__name__, time.monotonic() - t0))


def sender(port, delay_s):
    link = pp_stage.Link(f"127.0.0.1:{port}", 0, "cpu", timeout_s=60)
    time.sleep(delay_s)
    try:
        link.send_obj({"op": "fwd"})
    except Exception:
        pass


def run(port, timeout_s, delay_s):
    ctx = mp.get_context("spawn")
    out = ctx.Queue()
    procs = [ctx.Process(target=receiver, args=(port, timeout_s, out)),
             ctx.Process(target=sender, args=(port, delay_s))]
    for p in procs:
        p.start()
    pg_timeout = out.get(timeout=120)
    assert pg_timeout == timeout_s, (pg_timeout, timeout_s)
    res = out.get(timeout=120)
    for p in procs:
        p.join(timeout=30)
        if p.is_alive():
            p.kill()
    return res


def main():
    ok = True
    # The sender is late by 4 s: a 20 s link waits for it.
    state, got, waited = run(29631, 20, 4)
    print({"case": "wait shorter than the timeout", "state": state, "got": got, "waited_s": round(waited, 1)})
    ok &= state == "ok" and got == {"op": "fwd"} and waited >= 3.5
    # The sender is late by 12 s: a 3 s link gives up near 3 s, not at Gloo's 30 min or NCCL's 10 min default.
    state, got, waited = run(29632, 3, 12)
    print({"case": "wait longer than the timeout", "state": state, "error": got, "waited_s": round(waited, 1)})
    ok &= state == "error" and 2.5 <= waited < 11
    print({"default_timeout_s": pp_stage.LINK_TIMEOUT_S})
    ok &= "PP_LINK_TIMEOUT_S" in os.environ or pp_stage.LINK_TIMEOUT_S == 7200
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
