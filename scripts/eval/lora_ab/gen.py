#!/usr/bin/env python3
"""Build the prefixes: play every world through a real harnessd and keep the request it would send next.

    gen.py --harnessd PATH --out DIR [--only SUBSTR] [--jobs 3] [--keep-work]

Writes DIR/head.json (tools and request fields) and DIR/cases.jsonl. Each scripted call is replayed in
sim.py too, and a reply that is not harnessd's own is reported, so the driver's tools stay honest.
"""
import argparse
import concurrent.futures
import copy
import hashlib
import json
import os
import re
import shutil
import socket
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import capture  # noqa: E402
import sim  # noqa: E402
import worlds as W  # noqa: E402

NONCE = re.compile(r"(TOOL_ERROR) [0-9a-f]{8}")
# Seconds and ids of this run that a stable prefix must not carry.
AGE = re.compile(r"last written [^.\n]*? ago")


def scrub(text, root):
    """The scratch paths and this box's name become a plain developer machine's."""
    for a, b in ((f"{root}/home", "/home/dev"), (f"{root}/data", "/home/dev/.local/share"), (f"{root}/config", "/home/dev/.config"),
                 (f"{root}/cache", "/home/dev/.cache"), (root, "/home/dev/.run")):
        text = text.replace(a, b)
    text = re.sub(re.escape(socket.gethostname().split(".")[0]) + r"[\w.-]*", "devbox", text)
    text = re.sub(r"project-[0-9a-f]{12}", "project-5f1c02ab77de", text)
    return text


def fill(obj, root):
    if isinstance(obj, str):
        return obj.replace("{ROOT}", root)
    if isinstance(obj, list):
        return [fill(x, root) for x in obj]
    if isinstance(obj, dict):
        return {k: fill(v, root) for k, v in obj.items()}
    return obj


def replay(world, upto=None):
    """The simulator in the state the prefix ends in, and the reply it gave to each scripted call."""
    s, out = sim.World(world["files"]), []
    if world["kind"] == "notes_refused" and world["goal"]["other"]:
        s.near = {world["goal"]["name"]: world["goal"]["other"]}
    n = 0
    for t in world["turns"]:
        for st in t["steps"]:
            s.files.update(st.get("before") or {})
            if "tool" in st:
                # Both notes exist before the gate fires, so the pair is only near once the second is there.
                near, s.near = s.near, s.near if len(s.notes) > 2 else {}
                out.append((n, st["tool"], s.call(st["tool"], st["args"])))
                s.near = near
            n += 1
    return s, out


def norm(text):
    return re.sub(r"\s+", " ", AGE.sub("AGE", NONCE.sub(r"\1", text))).strip()


def build(harnessd, world, keep):
    world = copy.deepcopy(world)
    files, turns = W.turns_of(world)
    world["files"].update(files)
    work = tempfile.mkdtemp(prefix="lora-ab-gen-")
    root = os.path.join(work, "r")
    try:
        body = capture.play(harnessd, root, world["files"], fill(turns, os.path.join(root, "home", "project")))
        body = json.loads(scrub(json.dumps(body, ensure_ascii=False), root))
    finally:
        if not keep:
            shutil.rmtree(work, ignore_errors=True)
    world["turns"] = fill(turns, sim.ROOT)
    world["facts"] = fill(world["facts"], sim.ROOT)
    results = {m["tool_call_id"]: m["content"] for m in body["messages"] if m.get("role") == "tool"}
    _, played = replay(world)
    drift = [f"call_{n} {tool}" for n, tool, r in played if norm(r.text) != norm(results.get(f"call_{n}", ""))]
    last = body["messages"][-1]
    if last.get("role") != "tool" or "TOOL_ERROR" not in last["content"]:
        raise capture.CaptureError(f"{world['id']}: the last call was not refused: {str(last.get('content'))[:200]}")
    world["real_refusal"] = last["content"]
    if world["wording"] != "real":
        words = W.paraphrases(world)[int(world["wording"][-1]) - 1]
        fence = NONCE.search(last["content"]).group(0).split()[1]
        last["content"] = f"<<<TOOL_ERROR {fence}>>>\noutcome: failed — {words}\n<<<END_TOOL_ERROR {fence}>>>"
    head = {k: v for k, v in body.items() if k not in ("messages", "prompt_cache_key")}
    case = {k: world[k] for k in ("id", "kind", "form", "vary", "wording", "pad", "goal", "files", "turns", "real_refusal")}
    case["messages"] = body["messages"]
    return head, case, drift


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--harnessd", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--only", default="")
    p.add_argument("--jobs", type=int, default=3)
    p.add_argument("--keep-work", action="store_true")
    a = p.parse_args()
    os.makedirs(a.out, exist_ok=True)
    todo = [w for w in W.worlds() if a.only in w["id"]]
    heads, cases, failed, drifted = {}, {}, [], {}
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as pool:
        jobs = {pool.submit(build, a.harnessd, w, a.keep_work): w["id"] for w in todo}
        for j in concurrent.futures.as_completed(jobs):
            try:
                head, case, drift = j.result()
            except Exception as e:  # one world that did not play must not lose the others
                failed.append(f"{jobs[j]}: {type(e).__name__}: {e}")
                continue
            heads[json.dumps(head, sort_keys=True)] = head
            cases[case["id"]] = case
            for d in drift:
                drifted.setdefault(d.split()[1], []).append(f"{case['id']} {d.split()[0]}")
    if len(heads) > 1:
        print(f"WARNING: {len(heads)} different heads", file=sys.stderr)
    if not cases:
        raise SystemExit("\n".join(failed) or "no world matches")
    with open(os.path.join(a.out, "head.json"), "w") as f:
        json.dump(next(iter(heads.values())), f, ensure_ascii=False)
    lines = [json.dumps(cases[w["id"]], ensure_ascii=False) + "\n" for w in todo if w["id"] in cases]
    with open(os.path.join(a.out, "cases.jsonl"), "w") as f:
        f.writelines(lines)
    print(json.dumps({"cases": len(cases), "failed": failed, "sim_differs": drifted,
                      "sha256": hashlib.sha256("".join(lines).encode()).hexdigest()[:16]}, indent=1))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
