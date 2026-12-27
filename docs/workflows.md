# Workflows

A workflow is a Rust program compiled to `wasm32-unknown-unknown` that says what to run and in what
order. The host runs it, writes every step to a journal, and can take the run up again after a
crash. The module itself has no files, no network and no clock: a step is the only thing it can ask
for. The design and the later slices are in [design/wasm-workflows.md](design/wasm-workflows.md).

One kind of step exists today: a command.

## Run one

```sh
cd plugins/examples/repo-facts
cargo build --release --target wasm32-unknown-unknown
cd ~/some/checkout
letibot workflow run --manifest .../repo-facts/workflow.toml .../repo_facts.wasm
```

The result is JSON on stdout. Progress is on stderr.

| verb | what it does |
|---|---|
| `workflow run [--manifest FILE] MODULE [ARGS...]` | start a run in this folder |
| `workflow resume RUN` | take up a run whose process is gone |
| `workflow ls [--json]` | every run on this box, newest first |

Exit status: 0 done, 1 failed, 2 not run, 3 stopped without an end.

## What it may do

`workflow.toml` beside the module, or the file `--manifest` names, is the grant:

```toml
name = "repo-facts"
purpose = "What a checkout is at."

[grant]
exec = ["git"]
```

`exec` lists the programs a command step may start. A step that names another one is not run, and the
workflow gets a `refused` error. A key this host does not know refuses the whole manifest.

The grant limits what the module can ask for. It is not a sandbox around the program: a granted
program runs with the authority of whoever started the run, and `sh` in the list grants everything.

## Write one

```rust
use letibot_workflow::export_workflow;
use letibot_workflow::guest::{Command, Ctx, Error};

async fn count(ctx: Ctx, _args: Vec<String>) -> Result<u64, Error> {
    let git = |w: &[&str]| Command::new(std::iter::once("git").chain(w.iter().copied()));
    let head = ctx.run("head", git(&["rev-parse", "HEAD"])).await?.text()?;
    ctx.run("count", git(&["rev-list", "--count", &head]).idempotent()).await?.json()
}

export_workflow!(count);
```

- Steps asked for before either is awaited run side by side, up to 8 at once. `ctx.all` waits for a
  list of them.
- A step's edges come from the code: it depends on the steps its branch had awaited.
- `.deadline_s(n)` stops the command and its process group. `.dir(path)` sets the folder.
- `.idempotent()` says the command may run again when its outcome was lost.
- The function runs again from the top after each step, with the recorded outcomes. It has to ask
  for the same steps given the same outcomes, so nothing in it may depend on chance.
- 64 KiB of a command's stdout reaches the workflow. The whole of it is in the step's folder.

## After a crash

A step is journaled before it starts and runs in a process of its own, so it finishes when the
driver dies. `resume` then reads its result, waits for it, or starts it when nothing had. A step
that was running and left no result is not run again: the workflow gets `unknown_outcome` and
decides. An idempotent step is tried up to 3 times.

A run stops, and stays open, when a replay asks for something else than the journal has, when its
history passes 1 MiB, or when one replay costs more fuel than a call has.

## Where it is

- `<store>/workflows/runs/<run>/`: the module, the manifest, `journal.ndjson` and a folder per step
  with its full output. The store is `$LETIBOT_STORE`, else the data directory. Nothing deletes a
  run yet.
- The board of the seat `<box>/workflows`: a row per run and one per step, with the edges between
  them. The ten newest finished runs stay on it.
