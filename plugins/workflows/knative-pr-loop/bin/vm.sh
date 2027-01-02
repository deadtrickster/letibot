#!/usr/bin/env bash
# vm.sh: one node of the loop, run in the untrusted firecode VM that a pull request's tree lives in.
#
#   vm.sh up|down|checkout|unit|act|e2e|proof --run RUN --node NODE --out DIR --project DIR \
#         [--kernel k8s] [--vcpu 8] [--mem 16384] [--pr N] [--repo owner/name] [--script FILE]
#
# Everything this loop runs against a pull request goes through here, and this is the one place the
# firecode flags are written:
#
#   firecode up   --untrusted --net --kernel k8s --mem 16384 --vcpu 8 --project DIR
#   firecode exec --untrusted --net --project DIR [--add-dir DIR] -- bash guest.sh STAGE ...
#   firecode down --project DIR
#
# `--untrusted` is the rule (firecode #13986): no config drive, no credentials, no host env, no
# relays, nothing copied out, and no network beyond egress. A plain VM on this box holds agent
# logins and reaches the LAN, so a repository's code must never run in one. `--net` is what lets the
# guest fetch modules and kind images, and `--kernel k8s` is the kernel with the netfilter modules
# kube-proxy needs, which is what replaced the hand-written DNAT workaround the first hand run
# needed. `--no-jail` does not appear here and must not.
#
# Nothing is copied out of the guest, because `--untrusted` would not allow it: the guest prints
# `LOOP_JSON {…}` lines on stdout, and they are the only thing that leaves. stdout of this script is
# therefore exactly one JSON line, the node's evidence; the firecode output and the guest's human log
# go to the files named in `log_paths`. python3 assembles the envelope; without it the node refuses
# rather than reporting a run it cannot describe.
set -euo pipefail

now_ms() {
  local n
  n=$(date +%s%3N 2>/dev/null || true)
  case "$n" in
    '' | *[!0-9]*) printf '%s000' "$(date +%s)" ;;
    *) printf '%s' "$n" ;;
  esac
}

stage=${1:-}
case "$stage" in
  up | down | checkout | unit | act | e2e | proof) : ;;
  *)
    echo "vm.sh: say up, down, checkout, unit, act, e2e or proof" >&2
    exit 2
    ;;
esac
shift || true

run=""
node=""
node_label=""
out=""
project=""
kernel=k8s
vcpu=8
mem=16384
pr=""
repo=""
script=""
base=main
# Where the knative layer's own `act-ci.sh` lives, when the box has one. Read-only at the same path
# inside the guest, which is what `--add-dir` is for.
act_dir=${KNATIVE_FIRECODE_DIR:-$HOME/Projects/knative/firecode}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --run)
      run=$2
      shift 2
      ;;
    --node)
      node=$2
      shift 2
      ;;
    --node-label)
      node_label=$2
      shift 2
      ;;
    --out)
      out=$2
      shift 2
      ;;
    --project)
      project=$2
      shift 2
      ;;
    --kernel)
      kernel=$2
      shift 2
      ;;
    --vcpu)
      vcpu=$2
      shift 2
      ;;
    --mem)
      mem=$2
      shift 2
      ;;
    --pr)
      pr=$2
      shift 2
      ;;
    --repo)
      repo=$2
      shift 2
      ;;
    --script)
      script=$2
      shift 2
      ;;
    --base)
      base=$2
      shift 2
      ;;
    *)
      echo "vm.sh: $1 is not one of its words" >&2
      exit 2
      ;;
  esac
done

# The file is named by the slug; the evidence names the node the way the run's result does, so one
# node is one string wherever a person meets it.
[ -n "$node_label" ] || node_label=$node

for required in run node out project; do
  case "$required" in
    run) value=$run ;;
    node) value=$node ;;
    out) value=$out ;;
    project) value=$project ;;
  esac
  [ -n "$value" ] || {
    echo "vm.sh: --$required is required" >&2
    exit 2
  }
done

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
log_dir="$out/$run"
mkdir -p "$log_dir"
json_out="$log_dir/$node.json"
fire_log="$log_dir/$node.firecode.log"
guest_log="$log_dir/$node.guest.log"
events="$log_dir/$node.events"
: >"$events"
# The node's two logs, created whether or not anything lands in them: a page that shows a path
# should find a file there, empty or not.
: >>"$fire_log"
: >>"$guest_log"
started=$(now_ms)

# A string as a JSON string, for the step lines this script adds itself.
jesc() {
  local s=${1-}
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  s=${s//$'\t'/ }
  s=${s//$'\r'/ }
  s=${s//$'\n'/ }
  printf '%s' "$s"
}

# One host-side command of this node. It joins the guest's own steps in the evidence: a person
# reading the node should see the clone next to the build, not in a different file.
run_host() {
  local label=$1
  shift
  local rc=0 started_at elapsed_ms
  printf 'vm: + %s\n' "$label" >&2
  started_at=$(now_ms)
  "$@" >>"$fire_log" 2>&1 || rc=$?
  elapsed_ms=$(($(now_ms) - started_at))
  printf 'LOOP_JSON {"event":"step","argv":"%s","exit":%s,"elapsed_ms":%s}\n' \
    "$(jesc "$label")" "$rc" "$elapsed_ms" >>"$events"
  return "$rc"
}

# What the guest needs to see of the host: its own folder, and the proof script's folder when the
# node has one. Both read-only, both at the same path inside.
add=()
[ -n "$script" ] && add+=(--add-dir "$(dirname -- "$script")")
[ -n "$act_dir" ] && [ -d "$act_dir" ] && add+=(--add-dir "$act_dir")

rc=0
# Whether this node reached `firecode up`. The loop reads it to decide whether there is a VM left to
# stop: a guest that refused is a VM that exists, and a node that never got this far booted nothing.
booted=0
case "$stage" in
  up)
    # The tree the VM mounts is the base branch and nothing else: no `pull/N/head` ref, no PR
    # object, until the guest asks for one. A host that holds agent logins may hold the public base
    # branch of an open-source repository; it must never hold or run a contributor's code.
    # Does this path already hold a tree? Ask git rather than the filesystem alone: a linked worktree
    # keeps its `.git` as a `gitdir:` file, and `[ -d .git ]` reads that as "no repo", so the loop
    # cloned into a directory that exists and git answered 128. Both PR chains died that way on the
    # 2027-01-02 tick. The directory test stays because it is the cheap one and because a git that
    # says yes about a path that is not there is not a git worth trusting.
    if [ -d "$project" ] && git -C "$project" rev-parse --git-dir >/dev/null 2>&1; then
      run_host "git fetch --no-tags origin $base" git -C "$project" fetch --no-tags origin "$base" || rc=$?
      run_host "git checkout $base" git -C "$project" checkout "$base" || rc=$?
      run_host "git reset --hard origin/$base" git -C "$project" reset --hard "origin/$base" || rc=$?
    elif [ -d "$project" ] && [ -n "$(ls -A -- "$project" 2>/dev/null)" ]; then
      # Not a repository, and not empty. That is somebody else's directory and it stays as it is:
      # the loop clones into a path of its own (--checkout is the loop's folder), it does not clear
      # a path it did not make.
      printf '{"schema":1,"node":"%s","kind":"command","stage":"up","status":"refused","commands":[],"skipped":[],"facts":{},"log_paths":[],"why":"%s exists, is not empty and is not a git repository: this loop will not write into a directory it does not own"}\n' \
        "$node_label" "$project" | tee "$json_out"
      exit 1
    else
      [ -n "$repo" ] || {
        printf '{"schema":1,"node":"%s","kind":"command","stage":"up","status":"refused","commands":[],"skipped":[],"facts":{},"log_paths":[],"why":"--repo is required to make %s from its base branch"}\n' \
          "$node_label" "$project" | tee "$json_out"
        exit 1
      }
      mkdir -p "$(dirname -- "$project")"
      run_host "git clone --branch $base https://github.com/$repo $project" \
        git clone --branch "$base" "https://github.com/$repo" "$project" || rc=$?
    fi
    if [ "$rc" -eq 0 ]; then
      printf 'vm: starting an untrusted VM for %s (kernel %s, %s MB, %s vcpu)\n' "$project" "$kernel" "$mem" "$vcpu" >&2
      booted=1
      firecode up --untrusted --net --kernel "$kernel" --mem "$mem" --vcpu "$vcpu" \
        --project "$project" >>"$fire_log" 2>&1 || rc=$?
    fi
    if [ "$rc" -eq 0 ]; then
      # The env stage is what asks the guest what it actually is. `--kernel k8s` is what was asked
      # for; `uname -r` and the run env are what the machine says about itself.
      firecode exec --untrusted --net --project "$project" -- \
        bash "$here/guest.sh" env --dir "$project" >>"$events" 2>>"$guest_log" || rc=$?
    else
      printf 'vm: firecode could not start the VM\n' >>"$guest_log"
    fi
    ;;
  down)
    printf 'vm: stopping %s\n' "$project" >&2
    firecode down --project "$project" >>"$fire_log" 2>&1 || rc=$?
    ;;
  *)
    [ "$stage" != "checkout" ] || [ -n "$pr" ] || {
      echo "vm.sh checkout: --pr is required" >&2
      exit 2
    }
    printf 'vm: running the %s stage in the untrusted guest at %s\n' "$stage" "$project" >&2
    guest=(bash "$here/guest.sh" "$stage" --dir "$project" --base "$base")
    [ -n "$pr" ] && guest+=(--pr "$pr")
    [ -n "$repo" ] && guest+=(--repo "$repo")
    [ -n "$script" ] && guest+=(--script "$script")
    firecode exec --untrusted --net --project "$project" ${add[@]+"${add[@]}"} -- \
      "${guest[@]}" >>"$events" 2>>"$guest_log" || rc=$?
    ;;
esac

elapsed=$(($(now_ms) - started))

if ! command -v python3 >/dev/null 2>&1; then
  # Without python3 there is no envelope, and a node that cannot describe itself is not a node that
  # passed. The raw logs are still there, and this says where.
  printf '{"schema":1,"node":"%s","kind":"command","stage":"%s","status":"refused","commands":[],"skipped":[],"facts":{},"log_paths":["%s","%s"],"started_ms":%s,"elapsed_ms":%s,"exit":%s,"why":"python3 is not on PATH: this node cannot assemble its own evidence"}\n' \
    "$node_label" "$stage" "$fire_log" "$guest_log" "$started" "$elapsed" "$rc" |
    tee "$json_out"
  exit 1
fi

LOOP_NODE=$node LOOP_NODE_LABEL=$node_label LOOP_STAGE=$stage LOOP_KERNEL=$kernel \
  LOOP_PROJECT=$project LOOP_VCPU=$vcpu LOOP_MEM=$mem LOOP_EXIT=$rc LOOP_BOOTED=$booted \
  LOOP_STARTED=$started LOOP_ELAPSED=$elapsed LOOP_EVENTS=$events \
  LOOP_LOGS="$fire_log
$guest_log" \
  python3 - >"$json_out" <<'PY'
import json
import os


def num(value, default=0):
    try:
        return int(value)
    except (TypeError, ValueError):
        return default


events = []
path = os.environ.get("LOOP_EVENTS", "")
if path and os.path.exists(path):
    with open(path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            line = line.strip()
            if not line.startswith("LOOP_JSON "):
                continue
            try:
                events.append(json.loads(line[len("LOOP_JSON "):]))
            except ValueError:
                pass

steps = [e for e in events if e.get("event") == "step"]
skipped = [e for e in events if e.get("event") == "skip"]
notes = [e.get("why", "") for e in events if e.get("event") == "note"]
facts = {e["key"]: e.get("value") for e in events if e.get("event") == "fact" and "key" in e}
refused = next((e for e in events if e.get("event") == "refused"), None)
env = next((e for e in events if e.get("event") == "env"), None)

exit_code = num(os.environ.get("LOOP_EXIT"))
stage = os.environ.get("LOOP_STAGE", "")
why = ""
if refused:
    status = "refused"
    why = refused.get("why") or "the guest refused the stage"
elif stage == "down":
    # Stopping a VM is not a thing the guest reports; the exit code is the whole answer.
    status = "pass" if exit_code == 0 else "fail"
    if exit_code:
        why = "firecode down exited %s" % exit_code
elif not events:
    # Nothing came out of the node at all. Saying "pass" here would be the worst thing this file
    # could do, so it says the node did not run and points at the logs.
    status = "failed"
    why = "the node printed no LOOP_JSON event; see log_paths"
elif exit_code != 0:
    status = "fail"
    why = "the stage exited %s" % exit_code
elif steps or env:
    status = "pass"
elif skipped:
    status = "skipped"
    why = "; ".join(s.get("why", "") for s in skipped if s.get("why"))
else:
    status = "failed"
    why = "the node printed events but no step; see log_paths"

out = {
    "schema": 1,
    "node": os.environ.get("LOOP_NODE_LABEL", ""),
    "kind": "command",
    "stage": stage,
    "status": status,
    "booted": os.environ.get("LOOP_BOOTED") == "1",
    "untrusted": bool(env and env.get("untrusted")),
    "kernel_requested": os.environ.get("LOOP_KERNEL", ""),
    "kernel_release": (env or {}).get("kernel", ""),
    "go": (env or {}).get("go", ""),
    "vm": {
        "project": os.environ.get("LOOP_PROJECT", ""),
        "vcpu": num(os.environ.get("LOOP_VCPU")),
        "mem_mb": num(os.environ.get("LOOP_MEM")),
        "net": True,
    },
    "commands": [
        {
            "argv": s.get("argv", ""),
            "exit": num(s.get("exit")),
            "elapsed_ms": num(s.get("elapsed_ms")),
        }
        for s in steps
    ],
    "skipped": [{"name": s.get("name", ""), "why": s.get("why", "")} for s in skipped],
    "facts": facts,
    "notes": notes,
    "log_paths": [
        p for p in os.environ.get("LOOP_LOGS", "").split("\n") if p and os.path.exists(p)
    ],
    "started_ms": num(os.environ.get("LOOP_STARTED")),
    "elapsed_ms": num(os.environ.get("LOOP_ELAPSED")),
    "exit": exit_code,
    "why": why,
}
print(json.dumps(out))
PY

cat "$json_out"

case "$rc" in
  0) exit 0 ;;
  *) exit 1 ;;
esac
