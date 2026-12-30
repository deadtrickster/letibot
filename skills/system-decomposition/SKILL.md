---
name: system-decomposition
description: Drive a fan-out of agents from a decomposition of the system - stages, then a graph of stage agents and fix agents, run as a workflow, with a live page showing each agent's progress
when_to_use: the operator asks for an audit, sweep or report across a whole system ("map X across the pipeline", "audit memory/latency/locking end to end", "make this a blueprint"), or code-reading-then-fixing work too big for one session
keywords: audit, sweep, pipeline, stages, decomposition, fan-out, workflow, graph, artifact, report, blueprint
---

# system-decomposition

The decomposition is the plan. The agents, the workflow graph and the live page are derived from
it, in that order. No agent starts before the decomposition exists as a file.

The reference run is the darwin memory audit of 12-30 (`stages.json`, `SPEC.md`, `FIX-SPEC.md`,
`clusters.json`, `build.py`, `template.html`, `publish.sh`). Copy those files and change what is
specific to the new concern.

## 1. Decomposition: `stages.json` and `SPEC.md`

Cut the system along its data flow, entry to exit, into 10-15 stages, each small enough for one
agent's context. Read the code to do it; do not guess from file names.

Each stage has a stable `id` (`s01-router`), a `title`, a `scope` (files, functions), `repo` and
`sha` (production's, not main's), the neighbours it takes input from and gives output to, and a
`brief_template`. `SPEC.md` says the concern, gives one worked example of the defect class, the
rules (read only, cite path:line, production sha, narrow reads, write early) and the answer
schema (`stage.schema.json`). A stage agent writes only `<id>/stage.json` and `notes.md`.

Before going on: every file on the data path belongs to exactly one stage, a request can be walked
through the edges, and no stage is bigger than one context.

## 2. Graph: nodes, edges, clusters

- One stage node per stage. They do not depend on each other and run in parallel.
- One fix node per cluster of suspects, grouped by code area so no two fix agents edit the same
  file. `clusters.json` holds the rule and, per cluster, its files, owner seat, port block and
  session. A fix node starts when the stage reports naming its files land, not after every stage.
- `FIX-SPEC.md` and `fix.schema.json`: base sha, confirm before fixing, bounded or correct by
  construction, exact outputs (or an env flag that defaults off), a test red on the base, where to
  build, the answer file `fix-<cluster>/fix.json`.
- A publish node depends on every report file and runs on each change.
- A close node merges the fix branches into one integration branch, runs one canary, measures the
  concern on production before and after, and records the verdicts in the reports.

Spread the nodes across doors (local and cloud) so one throttled provider does not stall the
graph. Each cluster gets its own port block.

## 3. Workflow: the graph as a letibot workflow

The files are the contract between nodes. The workflow reads `stages.json` and `clusters.json`,
starts a session per node with its brief filled in, checks each session's final answer against
its schema, writes the answer where the page reads it, and runs `publish.sh` after each file that
lands. The journal makes it durable: a restart resumes, and a finished node is not run again.

Until the workflow's session step exists, run the same graph by hand: one package per node
(`task` or `leticode_start`), a board row per node waiting on its child, and each fix package
started when its stage reports land.

## 4. Live page: the graph and every agent's progress

`build.py` and a self-contained `template.html` draw the pipeline from the stage edges, one panel
per node (its agent, state, last step and report) and the fix table. Agent progress comes from
`progress*.json` files beside the reports, one per writer, the newest `updated_ms` winning per
node:

```json
{"writer": "...", "nodes": {"<node id>": {"session": "...", "model": "...", "box": "...",
  "state": "queued|running|done|failed|not-real", "last_line": "...", "updated_ms": 0}}}
```

The workflow writes `progress.json`; a hand run writes its own `progress-<writer>.json`. The page
never polls agents itself. `publish.sh` republishes only when a file changed, on a one-minute
user timer, under one stable artifact id.

## Rules from the first run

- Ask every agent for one compact final message as well as its file.
- For a finding behind an env flag, check whether production sets the flag before ranking it.
- Never point audit or eval traffic at a production model door without its owner's word.
- Builds and tests run off the serving boxes, in each node's own directory and port block.
