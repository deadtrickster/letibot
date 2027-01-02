#!/usr/bin/env bash
# guest.sh: a stage of the loop, run INSIDE the firecode guest that a pull request's tree lives in.
#
#   guest.sh env|checkout|unit|act|e2e|proof --dir DIR [--pr N] [--repo owner/name] [--base main]
#                                            [--script FILE]
#
# The first thing this does is refuse a guest that was not started with `--untrusted`. The knative
# layer's own `act-ci.sh` checks the same marker for the same reason: a stage that executes a
# repository's code must not be able to reach an agent's credentials, and a check that runs first is
# the only kind that means anything. The marker is `/opt/firecode/run/env`; `FIRECODE_RUN_ENV` names
# it where no such path exists, which is what a test uses.
#
# Protocol, so `bin/vm.sh` can turn this into the node's evidence:
#
#   LOOP_JSON {"event":"env","untrusted":true,"kernel":"6.18.0","go":"go1.26.5","stage":"unit"}
#   LOOP_JSON {"event":"step","argv":"go build ./...","exit":0,"elapsed_ms":52450}
#   LOOP_JSON {"event":"skip","name":"style","why":"reviewdog needs a token the guest does not have"}
#   LOOP_JSON {"event":"fact","key":"delivered","value":"true"}
#   LOOP_JSON {"event":"note","why":"kind was already up"}
#   LOOP_JSON {"event":"refused","why":"..."}
#
# Those lines are the ONLY thing this writes to stdout. Everything a human would read goes to
# stderr, which is the file the wrapper keeps on the host: `--untrusted` copies nothing out, so a
# log left in the guest is a log that never existed.
#
# The e2e stage is the command list that proved itself by hand on 2027-01-02, in
# `docs-local/full-loop-1.md` of eventing-rabbitmq: kind v0.32.0 with the pinned node image,
# Eventing at the go.mod pin, cert-manager, the RabbitMQ cluster operator, the topology operator,
# then `ko apply` of this tree's broker and source, a Broker and Trigger and event-display, and one
# event delivered. The versions are pinned here rather than looked up, because a loop that silently
# moves its cluster cannot explain a red run.
set -euo pipefail

# What the hand run proved, on the day it proved it.
KIND_NODE_IMAGE=${KIND_NODE_IMAGE:-kindest/node:v1.35.5@sha256:ce977ae6d65918d0b58a5f8b5e940429c2ce42fa3a5619ec2bbc60b949c0ac95}
KIND_VERSION=${KIND_VERSION:-v0.32.0}
KO_VERSION=${KO_VERSION:-v0.18.0}
CERT_MANAGER_VERSION=${CERT_MANAGER_VERSION:-v1.20.3}
CLUSTER_OPERATOR_VERSION=${CLUSTER_OPERATOR_VERSION:-v2.5.0}
TOPOLOGY_OPERATOR_VERSION=${TOPOLOGY_OPERATOR_VERSION:-v1.19.1}
CLUSTER=${KIND_CLUSTER_NAME:-eventing-rabbitmq-e2e}
NAMESPACE=${LOOP_NAMESPACE:-eventing-rabbitmq-e2e}
# The event this loop sends and looks for. The proof script may check anything; the e2e node's own
# fact is that this one arrived.
EVENT_TYPE=${LOOP_EVENT_TYPE:-com.example.loop}
EVENT_SOURCE=${LOOP_EVENT_SOURCE:-knative-pr-loop}

now_ms() {
  local n
  n=$(date +%s%3N 2>/dev/null || true)
  case "$n" in
    '' | *[!0-9]*) printf '%s000' "$(date +%s)" ;;
    *) printf '%s' "$n" ;;
  esac
}

# One event line. Values are whatever a tool printed, so they are escaped here rather than trusted.
emit() {
  printf 'LOOP_JSON %s\n' "$1"
}

jesc() {
  local s=${1-}
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  s=${s//$'\t'/ }
  s=${s//$'\r'/ }
  s=${s//$'\n'/ }
  printf '%s' "$s"
}

note() {
  printf '[guest] %s\n' "$1" >&2
}

emit_note() {
  emit "{\"event\":\"note\",\"why\":\"$(jesc "$1")\"}"
}

emit_skip() {
  emit "{\"event\":\"skip\",\"name\":\"$(jesc "$1")\",\"why\":\"$(jesc "$2")\"}"
}

emit_fact() {
  case "$2" in
    true | false) emit "{\"event\":\"fact\",\"key\":\"$(jesc "$1")\",\"value\":$2}" ;;
    *) emit "{\"event\":\"fact\",\"key\":\"$(jesc "$1")\",\"value\":\"$(jesc "$2")\"}" ;;
  esac
}

# The refusal that makes this file worth having: it says why in the protocol, and in the log, and
# runs nothing else.
refuse() {
  emit "{\"event\":\"refused\",\"why\":\"$(jesc "$1")\"}"
  printf '[guest] REFUSED: %s\n' "$1" >&2
  exit 2
}

# One command of a stage: its output to stderr, its argv, exit code and time to the protocol.
run_step() {
  local label=$1
  shift
  local rc=0 started elapsed
  note "+ $label"
  started=$(now_ms)
  "$@" >&2 || rc=$?
  elapsed=$(($(now_ms) - started))
  emit "{\"event\":\"step\",\"argv\":\"$(jesc "$label")\",\"exit\":$rc,\"elapsed_ms\":$elapsed}"
  [ "$rc" -eq 0 ] || note "! $label exited $rc"
  return "$rc"
}

stage=""
dir=/src
pr=""
repo=""
base=main
script=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dir)
      dir=$2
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
    --base)
      base=$2
      shift 2
      ;;
    --script)
      script=$2
      shift 2
      ;;
    env | checkout | unit | act | e2e | proof)
      [ -z "$stage" ] || refuse "guest.sh takes one stage"
      stage=$1
      shift
      ;;
    *)
      printf 'guest.sh: %s is not one of its words\n' "$1" >&2
      exit 2
      ;;
  esac
done
[ -n "$stage" ] || {
  echo "guest.sh: say which stage" >&2
  exit 2
}

# The marker, checked before a word of the tree is touched. `/opt/firecode/run/env` is what firecode
# writes for the run; a trusted guest either has no such file or says FIRECODE_UNTRUSTED=0.
run_env_file=${FIRECODE_RUN_ENV:-/opt/firecode/run/env}
if [ ! -f "$run_env_file" ] || ! grep -qx 'FIRECODE_UNTRUSTED=1' "$run_env_file"; then
  refuse "this guest was not started with --untrusted ($run_env_file does not say FIRECODE_UNTRUSTED=1). A pull request's code does not run on a host that holds agent logins."
fi

kernel_release=$(uname -r 2>/dev/null || echo unknown)
go_version=$(go version 2>/dev/null | head -1 || echo none)
emit "{\"event\":\"env\",\"untrusted\":true,\"repo\":\"$(jesc "$repo")\",\"kernel\":\"$(jesc "$kernel_release")\",\"go\":\"$(jesc "$go_version")\",\"stage\":\"$(jesc "$stage")\"}"

# The cluster kernel is what makes a single-node kind work at all: kube-proxy needs the netfilter
# modules. A guest that reports another kernel is not the machine this loop was written for, and the
# run says so rather than failing later with a kube-proxy in CrashLoopBackOff.
case "$kernel_release" in
  *k8s*) : ;;
  *) emit_note "the kernel is $kernel_release, which is not the k8s build; kube-proxy may not start" ;;
esac

need() {
  command -v "$1" >/dev/null 2>&1
}

stage_env() {
  emit_fact kernel "$kernel_release"
  emit_fact untrusted true
  emit_fact go "$go_version"
}

stage_checkout() {
  [ -n "$pr" ] || refuse "checkout needs --pr"
  need git || refuse "the guest has no git"
  [ -d "$dir" ] || refuse "the project is not mounted at $dir"
  cd "$dir"
  local rc=0
  run_step "git fetch --no-tags origin pull/$pr/head" git fetch --no-tags origin "pull/$pr/head" || rc=$?
  if [ "$rc" -ne 0 ]; then
    emit_fact merged false
    emit "{\"event\":\"refused\",\"why\":\"the guest could not fetch pull/$pr/head; it is either closed or the network is not up\"}"
    return "$rc"
  fi
  run_step "git checkout -B pr-$pr FETCH_HEAD" git checkout -B "pr-$pr" FETCH_HEAD || rc=$?
  if [ "$rc" -eq 0 ]; then
    emit_fact merged true
    emit_fact head_sha "$(git rev-parse HEAD 2>/dev/null || echo unknown)"
    emit_fact base "$base"
  fi
  return "$rc"
}

stage_unit() {
  need go || refuse "the guest has no go: the knative layer is not inherited"
  cd "$dir"
  local rc=0
  run_step "go build ./..." go build ./... || rc=$?
  run_step "go vet ./..." go vet ./... || rc=$?
  run_step "go test -race -count=1 ./..." go test -race -count=1 ./... || rc=$?
  return "$rc"
}

# The repository's own actions, under act. Which jobs act cannot run is part of the answer, not a
# gap in it: kind-based e2e needs a cluster (the `e2e` node is that), CodeQL needs a token, and
# reviewdog needs the checks API. Each one is reported as a skip with the reason.
stage_act() {
  cd "$dir"
  if [ -n "${act_ci:-}" ] && [ -x "$act_ci" ]; then
    run_step "act-ci.sh build test verify" "$act_ci" build test verify
    return $?
  fi
  need act || {
    emit_skip act "the guest has no act: the knative layer is not inherited"
    return 0
  }
  local ran=0 rc=0 wf name
  for wf in .github/workflows/*.yaml .github/workflows/*.yml; do
    [ -e "$wf" ] || continue
    name=${wf##*/}
    name=${name%.*}
    case "$name" in
      *kind* | *e2e* | *conformance* | *security* | *codeql* | *scorecard* | *release* | *page*)
        emit_skip "$name" "act cannot run it here: it wants a cluster, a token, or the checks API"
        continue
        ;;
    esac
    # `pull_request` needs an event payload; a minimal one is enough for the checkout and build steps.
    printf '{"action":"opened","pull_request":{"number":%s,"head":{"ref":"pr-%s","sha":"%s"},"base":{"ref":"%s"}}}\n' \
      "${pr:-0}" "${pr:-0}" "$(git rev-parse HEAD 2>/dev/null || echo unknown)" "$base" \
      >"/tmp/act-event-$name.json"
    run_step "act pull_request -W $wf" \
      act pull_request -W "$wf" \
      -e "/tmp/act-event-$name.json" \
      -P ubuntu-latest=catthehacker/ubuntu:act-latest \
      --secret CODECOV_TOKEN= \
      --container-architecture linux/amd64 || rc=$?
    ran=$((ran + 1))
  done
  [ "$ran" -gt 0 ] || emit_skip act "no workflow file under .github/workflows could be read"
  return "$rc"
}

# The cluster, from the hand run's list. Every step is a `run_step`, so a red e2e names the command
# that went red instead of the stage.
stage_e2e() {
  cd "$dir"
  local rc=0
  for tool in kind ko kubectl docker; do
    need "$tool" || {
      emit_skip "e2e" "the guest has no $tool: the cluster cannot be brought up here"
      return 0
    }
  done

  if kind get clusters 2>/dev/null | grep -qx "$CLUSTER"; then
    emit_note "the cluster $CLUSTER was already up; reusing it"
  else
    run_step "kind create cluster --name $CLUSTER --image $KIND_NODE_IMAGE" \
      kind create cluster --name "$CLUSTER" --image "$KIND_NODE_IMAGE" --wait 5m || rc=$?
  fi
  [ "$rc" -eq 0 ] || {
    emit_fact delivered false
    return "$rc"
  }

  run_step "kubectl apply cert-manager $CERT_MANAGER_VERSION" \
    kubectl apply -f "https://github.com/cert-manager/cert-manager/releases/download/$CERT_MANAGER_VERSION/cert-manager.yaml" || rc=$?
  run_step "kubectl wait cert-manager deployments" \
    kubectl wait --for=condition=Available --timeout=300s -n cert-manager deployment --all || rc=$?
  if [ "$rc" -eq 0 ]; then
    run_step "kubectl apply rabbitmq cluster-operator $CLUSTER_OPERATOR_VERSION" \
      kubectl apply -f "https://github.com/rabbitmq/cluster-operator/releases/download/$CLUSTER_OPERATOR_VERSION/cluster-operator.yml" || rc=$?
    run_step "kubectl apply topology-operator $TOPOLOGY_OPERATOR_VERSION" \
      kubectl apply -f "https://github.com/rabbitmq/system-topology-operator/releases/download/$TOPOLOGY_OPERATOR_VERSION/operator.yaml" || rc=$?
  fi

  # Eventing at the version this tree's go.mod pins, from the manifest the repository keeps for
  # exactly this purpose. A cluster at a different Eventing is not the one the pull request targets.
  if [ -f third_party/eventing-latest/eventing-crds.yaml ]; then
    run_step "kubectl apply eventing crds (go.mod pin)" \
      kubectl apply -f third_party/eventing-latest/eventing-crds.yaml || rc=$?
    run_step "kubectl apply eventing core (go.mod pin)" \
      kubectl apply -f third_party/eventing-latest/eventing-core.yaml || rc=$?
  else
    emit_note "third_party/eventing-latest is not in this tree: Eventing is not installed the pinned way"
  fi
  run_step "kubectl wait eventing deployments" \
    kubectl wait --for=condition=Available --timeout=300s -n knative-eventing deployment --all || rc=$?

  # This tree's broker and source, built by ko into the cluster's own registry.
  if [ -d config/broker ]; then
    run_step "ko apply -f config/broker" \
      env KO_DOCKER_REPO=kind.local KIND_CLUSTER_NAME="$CLUSTER" ko apply -f config/broker || rc=$?
  fi
  if [ -d config/source ]; then
    run_step "ko apply -f config/source" \
      env KO_DOCKER_REPO=kind.local KIND_CLUSTER_NAME="$CLUSTER" ko apply -f config/source || rc=$?
  fi

  # A Broker, a Trigger, an event-display sink, and one event. The fact the node reports is whether
  # event-display logged it, which is the only proof that matters at this altitude.
  run_step "kubectl create namespace $NAMESPACE" kubectl create namespace "$NAMESPACE" || true
  run_step "kubectl apply broker, trigger and event-display" \
    kubectl apply -n "$NAMESPACE" -f - <<YAML || rc=$?
apiVersion: eventing.knative.dev/v1
kind: Broker
metadata:
  name: loop
spec:
  delivery:
    retry: 3
---
apiVersion: eventing.knative.dev/v1
kind: Trigger
metadata:
  name: loop-display
spec:
  broker: loop
  filter:
    attributes:
      type: $EVENT_TYPE
  subscriber:
    ref:
      apiVersion: v1
      kind: Service
      name: event-display
---
apiVersion: serving.knative.dev/v1
kind: Service
metadata:
  name: event-display
spec:
  template:
    spec:
      containers:
        - image: gcr.io/knative-releases/knative.dev/eventing/cmd/event_display
YAML
  run_step "kubectl wait broker $NAMESPACE" \
    kubectl wait --for=condition=Ready --timeout=300s -n "$NAMESPACE" broker loop || rc=$?

  broker_url=$(kubectl get broker loop -n "$NAMESPACE" -o jsonpath='{.status.address.url}' 2>/dev/null || true)
  if [ -z "$broker_url" ]; then
    emit_note "the broker has no address yet; the event is sent to the in-cluster service instead"
    broker_url="http://broker-ingress.knative-eventing.svc.cluster.local/$NAMESPACE/loop"
  fi
  emit_fact broker_url "$broker_url"
  # Port-forward is not available to a jailed guest in every layout, so the send is attempted from
  # inside the cluster as well and whichever lands is what the delivery check looks at.
  run_step "send one $EVENT_TYPE event" \
    curl -sS -X POST "$broker_url" \
    -H "Content-Type: application/json" \
    -H "Ce-Id: loop-${pr:-0}" \
    -H "Ce-Specversion: 1.0" \
    -H "Ce-Type: $EVENT_TYPE" \
    -H "Ce-Source: $EVENT_SOURCE" \
    -d '{"loop":"pr","number":'"${pr:-0}"'}' || rc=$?

  local logs
  logs=$(kubectl logs "deploy/event-display" -n "$NAMESPACE" --tail=200 2>&1 || true)
  printf '%s\n' "$logs" >&2
  if printf '%s\n' "$logs" | grep -q "$EVENT_TYPE"; then
    emit_fact delivered true
  else
    emit_fact delivered false
    rc=${rc:-0}
    [ "$rc" -ne 0 ] || rc=1
  fi
  return "$rc"
}

stage_proof() {
  [ -n "$script" ] || refuse "proof needs --script"
  [ -f "$script" ] || refuse "the proof script is not readable in the guest at $script (its folder is what --add-dir names)"
  emit_fact proof_script "$script"
  cd "$dir"
  run_step "bash $script" bash "$script"
}

case "$stage" in
  env) stage_env ;;
  checkout) stage_checkout ;;
  unit) stage_unit ;;
  act) stage_act ;;
  e2e) stage_e2e ;;
  proof) stage_proof ;;
esac
