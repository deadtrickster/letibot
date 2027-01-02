//! knative-pr-loop: the Knative first-look chain as one DAG, with evidence at every node.
//!
//! ```text
//! letibot workflow run knative-pr-loop \
//!   --repo knative-extensions/eventing-rabbitmq \
//!   --bin ~/letibot-build/workflows/knative-pr-loop/bin \
//!   --state ~/.local/state/letibot/knative-pr-loop/seen.tsv \
//!   --out ~/letibot-build/reviews/loop \
//!   --review-dir ~/letibot-build/reviews \
//!   --checkout ~/Projects/knative/pr --max 2 --model mia
//! ```
//!
//! One run does this:
//!
//! ```text
//! intake ──┬── vm up ─ checkout ─ unit ─ act ─┐
//!          │                 └── files ───────┴── proof plan ── e2e ── proof ── vm down
//!          │                                                              │
//!          └── draft ── check draft ── decision ── mark  <────────────── draft
//! ```
//!
//! A pull request is the long chain: an untrusted VM with the cluster kernel builds it, unit-tests
//! it, runs its GitHub Actions under `act`, brings up kind with Eventing and the RabbitMQ operator
//! and delivers an event through this PR's broker, and then a session writes a draft first look in
//! the operator's voice from that evidence. An issue takes the short chain: a draft, a check, and
//! the decision. `mark` writes the head back as reviewed only when the chain actually ran: a review
//! that could not touch the PR's tree is retried rather than lost.
//!
//! The rule every node that touches a PR's tree obeys, and the reason the loop exists in this shape:
//! PR code never runs on a host that holds agent logins. It runs in `firecode up --untrusted --net
//! --kernel k8s`, and `bin/guest.sh` refuses a guest that was not started that way. Nothing is
//! copied out of that VM: the scripts print one JSON line out, and the human log stays in the file
//! the wrapper wrote. This loop never writes to GitHub at all, and it refuses an answer that says a
//! session posted.
//!
//! Every node leaves structured evidence, in the run's own folder (`<out>/<run id>/<node>.json`)
//! and in this result: `status`, the `commands` it ran with their exit codes and timings, where the
//! `log_paths` are, and the facts a reviewer needs (`untrusted`, `kernel_requested`,
//! `kernel_release`). That is what the shared run page renders; `letibot workflow watch RUN` draws
//! where the nodes stand.
//!
//! `--plan` prints the DAG from the definition and asks for nothing, which is how a person checks
//! what a run would do before giving it a VM.

use letibot_workflow::export_workflow;
use letibot_workflow::guest::{Command, Ctx, Error, Session};
use serde::Deserialize;
use serde_json::{Value, json};

export_workflow!(knative_pr_loop);

/// The evidence shape's version, so a page can tell what it is reading.
const SCHEMA: u8 = 1;

/// The door a session answers on when `--model` does not say. A cron loop fires around the clock,
/// including the weekday peak where the cloud doors are off-limits or rationed, so the default is a
/// local door; the grant names both this and the door the operator's own first-look runs on.
const DEFAULT_MODEL: &str = "mia";

/// Reviews one run has in flight when `--max` does not say. A review wants a VM of its own.
const DEFAULT_MAX: usize = 2;

/// The VM a PR's tree runs in. A single-node kind cluster and a `go test -race` of eventing-rabbitmq
/// do not fit in less: the first hand run of this loop had 3939 MB and could not start kube-proxy.
const DEFAULT_VCPU: u32 = 8;
const DEFAULT_MEM_MB: u32 = 16384;

/// The kernel, and not a flag: it is the one with the netfilter modules kube-proxy needs, which is
/// what replaced the hand-written DNAT workaround the first run needed. A run that could choose
/// another kernel would be a run that quietly stops working.
const KERNEL: &str = "k8s";

const INTAKE_S: u32 = 10 * 60;
const VM_UP_S: u32 = 25 * 60;
const CHECKOUT_S: u32 = 20 * 60;
const UNIT_S: u32 = 60 * 60;
const ACT_S: u32 = 90 * 60;
const E2E_S: u32 = 3 * 60 * 60;
const PROOF_S: u32 = 30 * 60;
const VM_DOWN_S: u32 = 5 * 60;
const FILES_S: u32 = 5 * 60;
const PLAN_S: u32 = 20 * 60;
const DRAFT_S: u32 = 30 * 60;
const CHECK_S: u32 = 60;
/// The operator answers on their own clock, and the schedule entry's own deadline bounds the run.
const DECISION_S: u32 = 4 * 60 * 60;

/// Where a node of the DAG belongs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chain {
    /// Once per run.
    Run,
    /// Per pull request.
    Pr,
    /// Per issue.
    Issue,
}

/// One node of the DAG as it is defined, before any item gives it a tag. This table is the only
/// place the shape of the loop is written: `--plan` prints it, the run walks it, and a test reads
/// it back.
struct NodeDef {
    /// The key without the item's tag. The empty suffix is the run's own `intake` node.
    suffix: &'static str,
    kind: &'static str,
    /// The suffixes whose results this node reads, in the order it reads them. `""` is `intake`.
    after: &'static [&'static str],
    chain: Chain,
    what: &'static str,
}

const NODES: &[NodeDef] = &[
    NodeDef {
        suffix: "",
        kind: "command",
        after: &[],
        chain: Chain::Run,
        what: "list the open pull requests and issues, diff them against the heads already seen",
    },
    NodeDef {
        suffix: "vm up",
        kind: "command",
        after: &[""],
        chain: Chain::Pr,
        what: "start this PR's own untrusted VM with --kernel k8s, and report what it is",
    },
    NodeDef {
        suffix: "checkout",
        kind: "command",
        after: &["vm up"],
        chain: Chain::Pr,
        what: "fetch pull/N/head inside the guest and merge it onto the base branch",
    },
    NodeDef {
        suffix: "unit",
        kind: "command",
        after: &["checkout"],
        chain: Chain::Pr,
        what: "go build, go vet, go test -race in the guest",
    },
    NodeDef {
        suffix: "act",
        kind: "command",
        after: &["unit"],
        chain: Chain::Pr,
        what: "the repository's own GitHub Actions under act, and which jobs act cannot run",
    },
    NodeDef {
        suffix: "files",
        kind: "command",
        after: &["checkout"],
        chain: Chain::Pr,
        what: "the files the pull request changes, read from GitHub with no write verb",
    },
    NodeDef {
        suffix: "proof plan",
        kind: "session",
        after: &["act", "files"],
        chain: Chain::Pr,
        what: "decide whether the diff changes observable behaviour, and write the script that shows it",
    },
    NodeDef {
        suffix: "e2e",
        kind: "command",
        after: &["proof plan"],
        chain: Chain::Pr,
        what: "kind, Eventing, the operator, this PR's broker, and one event delivered",
    },
    NodeDef {
        suffix: "proof",
        kind: "command",
        after: &["e2e"],
        chain: Chain::Pr,
        what: "run the proof script the plan wrote, against the cluster that is up",
    },
    NodeDef {
        suffix: "vm down",
        kind: "command",
        after: &["proof"],
        chain: Chain::Pr,
        what: "stop this PR's VM, whatever the nodes above it said",
    },
    NodeDef {
        suffix: "draft",
        kind: "session",
        after: &["vm down"],
        chain: Chain::Pr,
        what: "write the first look in the operator's voice from the evidence on disk",
    },
    NodeDef {
        suffix: "check draft",
        kind: "command",
        after: &["draft"],
        chain: Chain::Pr,
        what: "check the draft file exists, and say how big it is and what hash",
    },
    NodeDef {
        suffix: "decision",
        kind: "session",
        after: &["check draft"],
        chain: Chain::Pr,
        what: "put one row in front of the operator: post it, hold it, or ask the author",
    },
    NodeDef {
        suffix: "mark",
        kind: "command",
        after: &["decision"],
        chain: Chain::Pr,
        what: "write the head back as reviewed, so the next run is quiet about it",
    },
    NodeDef {
        suffix: "draft",
        kind: "session",
        after: &[""],
        chain: Chain::Issue,
        what: "write the first look at the issue from what GitHub says and the loop ran",
    },
    NodeDef {
        suffix: "check draft",
        kind: "command",
        after: &["draft"],
        chain: Chain::Issue,
        what: "check the draft file exists, and say how big it is and what hash",
    },
    NodeDef {
        suffix: "decision",
        kind: "session",
        after: &["check draft"],
        chain: Chain::Issue,
        what: "put one row in front of the operator: answer it, hold it, or close it",
    },
    NodeDef {
        suffix: "mark",
        kind: "command",
        after: &["decision"],
        chain: Chain::Issue,
        what: "write the issue back as reviewed, so the next run is quiet about it",
    },
];

/// A node's key: the suffix, and the item's tag when it has one.
fn node_key(suffix: &str, tag: &str) -> String {
    if suffix.is_empty() {
        "intake".to_string()
    } else {
        format!("{suffix} {tag}")
    }
}

/// The DAG as JSON, with `tag` as the placeholder a plan prints and a real tag when it is walked.
fn dag(tag: &str) -> Value {
    let nodes: Vec<Value> = NODES
        .iter()
        .map(|n| {
            json!({
                "key": node_key(n.suffix, tag),
                "kind": n.kind,
                "chain": match n.chain {
                    Chain::Run => "run",
                    Chain::Pr => "pr",
                    Chain::Issue => "issue",
                },
                "after": n.after.iter().map(|a| node_key(a, tag)).collect::<Vec<_>>(),
                "what": n.what,
            })
        })
        .collect();
    let mut edges = Vec::new();
    for n in NODES {
        for a in n.after {
            edges.push(json!([node_key(a, tag), node_key(n.suffix, tag)]));
        }
    }
    json!({ "nodes": nodes, "edges": edges })
}

/// What a run was asked for. Every flag is checked here, before a step is asked for.
#[derive(Debug, Clone)]
struct Args {
    run: String,
    repos: Vec<String>,
    bin: String,
    state: String,
    out: String,
    review_dir: String,
    review_prefix: String,
    /// The branch a worktree is made from and a pull request is merged onto. `main` in Knative.
    base: String,
    checkout: String,
    keyword: Option<String>,
    max: usize,
    limit: Option<usize>,
    model: String,
    vcpu: u32,
    mem: u32,
    e2e: bool,
    act: bool,
    all: bool,
    plan: bool,
}

fn parse(args: &[String], run: &str) -> Result<Args, Error> {
    let mut a = Args {
        run: run.to_string(),
        repos: Vec::new(),
        bin: String::new(),
        state: String::new(),
        out: String::new(),
        review_dir: String::new(),
        review_prefix: "knative".to_string(),
        base: "main".to_string(),
        checkout: String::new(),
        keyword: None,
        max: DEFAULT_MAX,
        limit: None,
        model: DEFAULT_MODEL.to_string(),
        vcpu: DEFAULT_VCPU,
        mem: DEFAULT_MEM_MB,
        e2e: true,
        act: true,
        all: false,
        plan: false,
    };
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let mut take = |what: &str| -> Result<String, Error> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| Error::failed(format!("`{flag}` wants {what}")))
        };
        match flag {
            "--repo" => a.repos.push(take("an owner/name")?),
            "--bin" => a.bin = take("the loop's script folder")?,
            "--state" => a.state = take("the file of heads already seen")?,
            "--out" => a.out = take("the folder evidence and logs go to")?,
            "--review-dir" => a.review_dir = take("the folder drafts go to")?,
            "--review-prefix" => a.review_prefix = take("the draft file name's first word")?,
            "--base" => a.base = take("the branch a worktree is made from")?,
            "--checkout" => a.checkout = take("the folder PR worktrees live in")?,
            "--keyword" => a.keyword = Some(take("a word to match")?),
            "--model" => a.model = take("a door the grant names")?,
            "--max" => a.max = number(&take("--max wants a count")?, "--max")?,
            "--limit" => a.limit = Some(number(&take("--limit wants a count")?, "--limit")?),
            "--vcpu" => a.vcpu = number(&take("--vcpu wants a count")?, "--vcpu")?,
            "--mem" => a.mem = number(&take("--mem wants megabytes")?, "--mem")?,
            "--no-e2e" => a.e2e = false,
            "--no-act" => a.act = false,
            "--all" => a.all = true,
            "--plan" => a.plan = true,
            other => {
                return Err(Error::failed(format!(
                    "`{other}` is not a word of this workflow: it takes --repo, --bin, --state, \
                     --out, --review-dir, --review-prefix, --checkout, --base, --keyword, --max, \
                     --limit, \
                     --model, --vcpu, --mem, --no-e2e, --no-act, --all, --plan. The kernel is not \
                     one of them: every node that touches a PR's tree runs with --kernel k8s, and a \
                     run that could choose another would only fail more quietly."
                )));
            }
        }
        i += 1;
    }
    for (flag, value) in [
        ("--bin", &a.bin),
        ("--state", &a.state),
        ("--out", &a.out),
        ("--review-dir", &a.review_dir),
        ("--checkout", &a.checkout),
    ] {
        if value.is_empty() {
            return Err(Error::failed(format!(
                "`{flag}` is required: it says where the loop's {flag} lives"
            )));
        }
    }
    if a.repos.is_empty() {
        return Err(Error::failed(
            "--repo is required: the loop will not guess which repository to watch",
        ));
    }
    if a.max == 0 {
        return Err(Error::failed(
            "--max wants at least 1: a run with no reviews in it is not a run",
        ));
    }
    if a.limit == Some(0) {
        return Err(Error::failed("--limit wants at least 1, or nothing at all"));
    }
    if a.vcpu == 0 || a.mem < 4096 {
        return Err(Error::failed(format!(
            "--vcpu {} and --mem {} will not run a single-node kind cluster: it wants 8 and 16384",
            a.vcpu, a.mem
        )));
    }
    Ok(a)
}

fn number<T>(text: &str, flag: &str) -> Result<T, Error>
where
    T: std::str::FromStr,
{
    text.trim()
        .parse::<T>()
        .map_err(|_| Error::failed(format!("`{flag}` wants a whole number, not {text:?}")))
}

pub async fn knative_pr_loop(ctx: Ctx, args: Vec<String>) -> Result<Value, Error> {
    let a = parse(&args, &ctx.run_id())?;

    if a.plan {
        // The DAG from the definition, and nothing else: no read, no VM, no session.
        let mut plan = dag("<repo>#<n>");
        plan["steps"] = json!([]);
        return Ok(json!({
            "schema": SCHEMA,
            "workflow": "knative-pr-loop",
            "run": a.run,
            "repos": a.repos,
            "plan": plan,
        }));
    }

    let mut notes = Vec::new();
    if !a.e2e {
        notes.push("--no-e2e: no cluster is brought up, so no delivery is proved".to_string());
    }
    if !a.act {
        notes.push("--no-act: the repository's own actions are not run".to_string());
    }

    let intake = intake(&ctx, &a).await?;
    let summary = intake.0;
    let mut items = order(intake.1);
    if let Some(limit) = a.limit {
        let cut = items.len().saturating_sub(limit);
        if cut > 0 {
            notes.push(format!(
                "{cut} item(s) were left for the next run by --limit"
            ));
        }
        items.truncate(limit);
    }

    let mut done: Vec<Value> = Vec::new();
    // `--max` at a time. A review wants a VM of its own and the host runs no more than eight steps
    // at once in any case, so batching is the bound a run may ask for, not a promise it can make.
    for batch in items.chunks(a.max) {
        let walked = ctx
            .all(batch.iter().map(|it| review(&ctx, &a, it.clone())))
            .await;
        done.extend(walked);
    }

    let reviewed = done.iter().filter(|i| i["draft"].is_string()).count();
    notes.push(format!(
        "{} of {} item(s) have a draft the loop checked; nothing was posted to GitHub",
        reviewed,
        done.len()
    ));

    Ok(json!({
        "schema": SCHEMA,
        "workflow": "knative-pr-loop",
        "run": a.run,
        "repos": a.repos,
        "kernel": KERNEL,
        "intake": summary,
        "items": done,
        "notes": notes,
        // The loop reads GitHub and writes files. A post is the operator's, off a draft.
        "posted_to_github": false,
    }))
}

/// Node 1: what is open that this loop has not looked at. The script owns the state file; this only
/// reads what it said.
async fn intake(ctx: &Ctx, a: &Args) -> Result<(Value, Vec<Item>), Error> {
    let mut argv = vec![
        "bash".to_string(),
        format!("{}/intake.sh", a.bin),
        "scan".to_string(),
        "--state".to_string(),
        a.state.clone(),
        "--out".to_string(),
        a.out.clone(),
        "--run".to_string(),
        a.run.clone(),
        "--node".to_string(),
        slug("intake"),
        "--node-label".to_string(),
        "intake".to_string(),
    ];
    if let Some(keyword) = &a.keyword {
        argv.push("--keyword".to_string());
        argv.push(keyword.clone());
    }
    if a.all {
        argv.push("--all".to_string());
    }
    for repo in &a.repos {
        argv.push("--repo".to_string());
        argv.push(repo.clone());
    }
    let ev = run(ctx, "intake", argv, INTAKE_S, true).await;
    if ev["status"] != "pass" {
        return Err(Error::failed(format!(
            "intake did not answer: {}",
            ev["why"].as_str().unwrap_or("no reason given")
        )));
    }
    let items = match &ev["items"] {
        Value::Array(list) => list
            .iter()
            .filter_map(|v| serde_json::from_value::<Item>(v.clone()).ok())
            .collect(),
        _ => Vec::new(),
    };
    Ok((
        json!({
            "status": ev["status"],
            "new": ev["new"].as_u64().unwrap_or(0),
            "updated": ev["updated"].as_u64().unwrap_or(0),
            "seen": ev["seen"].as_u64().unwrap_or(0),
            // What intake reported, before `--limit` cut the run down.
            "items": items.len(),
            "log_paths": ev["log_paths"].clone(),
            "path": ev["path"].clone(),
        }),
        items,
    ))
}

/// Pull requests first, then issues, each by number: the work that needs a VM starts as early as it
/// can, and the order does not change between runs of the same state.
fn order(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by_key(|i| (if i.kind == "pr" { 0 } else { 1 }, i.number));
    items
}

/// One item, start to finish. Nothing here returns `Err`: a node that could not run is a node that
/// says so in its evidence, because a review that found something wrong is a review that worked.
async fn review(ctx: &Ctx, a: &Args, it: Item) -> Value {
    let tag = it.tag();
    let pr = it.kind == "pr";
    let mut nodes: Vec<Value> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let project = format!("{}/{}-{}", a.checkout, it.tail(), it.number);
    // A draft never lands on top of another run's draft. The file carries this run's id and a
    // `<name>.latest.md` symlink points at the newest one that passed its check: on 2027-01-02 a
    // second chain wrote over the operator's own first look and the earlier text was gone, because
    // the drafts folder is not versioned.
    let draft_name = format!("{}-{}-{}", a.review_prefix, it.tail(), it.number);
    let draft_path = format!("{}/{}.{}.md", a.review_dir, draft_name, a.run);
    let latest_path = format!("{}/{}.latest.md", a.review_dir, draft_name);
    let proof_script = format!("{}/{}/{}/proof.sh", a.out, a.run, slug(&tag));

    // The VM, and the one question that decides the rest of the chain: is this guest untrusted?
    let mut guest_ok = false;
    // Whether a VM was booted at all. Teardown is decided on this, not on the node's status: a guest
    // that refused the marker check is a VM that exists.
    let mut booted = false;
    if pr {
        let key = node_key("vm up", &tag);
        // `--repo` and `--base` because this node makes the worktree the VM mounts, from the base
        // branch and from nothing else: no `pull/N/head` ref ever reaches the host.
        let mut up = stage(
            ctx,
            a,
            &key,
            "up",
            &project,
            &["--repo", &it.repo, "--base", &a.base],
            VM_UP_S,
        )
        .await;
        let reported = up["untrusted"].as_bool().unwrap_or(false);
        if up["status"] == "pass" && !reported {
            up["status"] = json!("refused");
            up["why"] = json!(format!(
                "the guest did not report FIRECODE_UNTRUSTED=1, so a PR's code does not run here: {}",
                up["why"].as_str().unwrap_or("no reason given")
            ));
        }
        guest_ok = up["status"] == "pass";
        booted = up["booted"].as_bool().unwrap_or(true);
        nodes.push(up);
        if !guest_ok {
            for stage in ["checkout", "unit", "act", "proof plan", "e2e", "proof"] {
                skipped.push(stage.to_string());
            }
        }
    }

    // The tree's own nodes, in the guest, in the order the DAG says. A node that could not run or
    // said the tree is red goes on the list and the chain goes on: a red build is what a first look
    // has to report, not a reason to stop looking.
    if pr && guest_ok {
        let key = node_key("checkout", &tag);
        nodes.push(
            stage(
                ctx,
                a,
                &key,
                "checkout",
                &project,
                &["--pr", &it.number.to_string(), "--repo", &it.repo],
                CHECKOUT_S,
            )
            .await,
        );

        let key = node_key("unit", &tag);
        nodes.push(stage(ctx, a, &key, "unit", &project, &[], UNIT_S).await);

        if a.act {
            let key = node_key("act", &tag);
            nodes.push(stage(ctx, a, &key, "act", &project, &[], ACT_S).await);
        } else {
            skipped.push("act".to_string());
        }
    }

    // What the pull request changes, read from GitHub. A read, on the host, of text: nothing of the
    // tree is executed to get it, and the draft needs it either way.
    let mut files = String::new();
    if pr {
        let key = node_key("files", &tag);
        let (ev, list) = changed_files(ctx, &key, &it).await;
        files = list;
        nodes.push(ev);
    }

    if pr && guest_ok {
        let key = node_key("proof plan", &tag);
        let plan = proof_plan(ctx, a, &key, &it, &nodes, &files, &proof_script).await;
        let touches_behavior = plan.0;
        nodes.push(plan.1);

        if a.e2e {
            let key = node_key("e2e", &tag);
            nodes.push(stage(ctx, a, &key, "e2e", &project, &[], E2E_S).await);
        } else {
            skipped.push("e2e".to_string());
        }

        if touches_behavior {
            let key = node_key("proof", &tag);
            nodes.push(
                stage(
                    ctx,
                    a,
                    &key,
                    "proof",
                    &project,
                    &["--script", &proof_script],
                    PROOF_S,
                )
                .await,
            );
        } else {
            skipped.push("proof".to_string());
        }
    }

    // The VM goes down whether or not the tree built and whether or not its guest passed the marker
    // check: a node that reached `firecode up` left 16 GB of someone else's box running, and a
    // refusal is that case exactly. A node that never got that far - no worktree, no `--repo` -
    // booted nothing, and its evidence says so.
    if pr && booted {
        let key = node_key("vm down", &tag);
        nodes.push(stage(ctx, a, &key, "down", &project, &[], VM_DOWN_S).await);
    }

    // The draft, from the evidence on disk. It happens even when the VM was refused: a first look
    // written from the diff and from CI is what the chain did before it had a VM at all, and the
    // draft says what did not run.
    let key = node_key("draft", &tag);
    let draft = draft(ctx, a, &key, &it, &nodes, &files, &draft_path).await;
    let verdict = draft.1.clone();
    let draft_ok = draft.0["status"] == "pass";
    nodes.push(draft.0);

    let key = node_key("check draft", &tag);
    let checked = check_draft(ctx, a, &key, &draft_path, &latest_path).await;
    let check_ok = checked["status"] == "pass";
    nodes.push(checked);

    let key = node_key("decision", &tag);
    let asked = decision(
        ctx,
        a,
        &key,
        &it,
        &tag,
        &draft_path,
        draft_ok && check_ok,
        &nodes,
    )
    .await;
    let decision = asked.1;
    nodes.push(asked.0);

    // The head is written back only when the chain actually ran. A refused node means the isolation
    // rule stopped it, and a failed one means a node could not run at all: both are retried, so a
    // review that never happened is not lost. A node that ran and found the build red is a review.
    let blocked: Vec<String> = nodes
        .iter()
        .filter(|n| matches!(n["status"].as_str(), Some("refused") | Some("failed")))
        .map(|n| {
            format!(
                "{}: {}",
                n["node"].as_str().unwrap_or("?"),
                n["why"].as_str().unwrap_or("")
            )
        })
        .collect();
    let mut marked = None;
    if blocked.is_empty() && draft_ok && check_ok {
        let key = node_key("mark", &tag);
        marked = Some(mark(ctx, a, &key, &it).await);
    }
    if let Some(ev) = marked {
        nodes.push(ev);
    }

    let verdict = if draft_ok {
        verdict
    } else {
        "no-draft".to_string()
    };

    json!({
        "tag": tag,
        "repo": it.repo,
        "number": it.number,
        "kind": it.kind,
        "head": it.head,
        "seen": it.seen,
        "author": it.author,
        "title": it.title,
        "url": it.url,
        "verdict": verdict,
        // The draft only when the file was written and checked; a claim is not a draft.
        "draft": if draft_ok && check_ok { json!(draft_path) } else { Value::Null },
        "decision": decision,
        "nodes": nodes,
        "skipped": skipped,
        "why": blocked.join("; "),
    })
}

/// Node 2 and its stages: one call to the wrapper, which owns the VM's argv and the log files.
async fn stage(
    ctx: &Ctx,
    a: &Args,
    key: &str,
    stage: &str,
    project: &str,
    extra: &[&str],
    deadline_s: u32,
) -> Value {
    let mut argv = vec![
        "bash".to_string(),
        format!("{}/vm.sh", a.bin),
        stage.to_string(),
        "--run".to_string(),
        a.run.clone(),
        "--node".to_string(),
        slug(key),
        "--node-label".to_string(),
        key.to_string(),
        "--out".to_string(),
        a.out.clone(),
        "--project".to_string(),
        project.to_string(),
        "--kernel".to_string(),
        KERNEL.to_string(),
        "--vcpu".to_string(),
        a.vcpu.to_string(),
        "--mem".to_string(),
        a.mem.to_string(),
    ];
    argv.extend(extra.iter().map(|s| s.to_string()));
    run(ctx, key, argv, deadline_s, false).await
}

/// Node 6: what the pull request changes. `gh pr diff --name-only` reads and writes nothing; the
/// list goes into the briefs so a session does not have to ask again for what the run already has.
async fn changed_files(ctx: &Ctx, key: &str, it: &Item) -> (Value, String) {
    let argv = vec![
        "gh".to_string(),
        "pr".to_string(),
        "diff".to_string(),
        it.number.to_string(),
        "--repo".to_string(),
        it.repo.clone(),
        "--name-only".to_string(),
    ];
    let (mut ev, list) = run_text(ctx, key, argv, FILES_S).await;
    if let Some(m) = ev.as_object_mut() {
        m.insert(
            "facts".to_string(),
            json!({ "files": list.lines().filter(|l| !l.trim().is_empty()).count() }),
        );
    }
    (ev, list)
}

/// Node 7: does this diff change behaviour a running broker can be observed doing, and what script
/// would show it. The session writes the script; this workflow only ever runs it in the guest.
async fn proof_plan(
    ctx: &Ctx,
    a: &Args,
    key: &str,
    it: &Item,
    nodes: &[Value],
    files: &str,
    proof_script: &str,
) -> (bool, Value) {
    let session = Session::new(proof_plan_brief(a, it, nodes, files, proof_script))
        .answer(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["touches_behavior", "why", "steps", "script"],
            "properties": {
                "touches_behavior": { "type": "boolean" },
                "why": { "type": "string" },
                "steps": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["name", "why"],
                        "properties": { "name": { "type": "string" }, "why": { "type": "string" } },
                    },
                },
                "script": {
                    "type": "string",
                    "description": "the absolute path of the proof script this session wrote",
                },
            },
        }))
        .model(a.model.clone())
        .deadline_s(PLAN_S);
    match ctx.session(key.to_string(), session).await {
        Err(error) => (false, failed_node(key, "session", &error, &a.out, &a.run)),
        Ok(answered) => match answered.json::<ProofPlan>() {
            Err(error) => (false, failed_node(key, "session", &error, &a.out, &a.run)),
            Ok(plan) => {
                let touched = plan.touches_behavior
                    && !plan.script.is_empty()
                    && plan.script.ends_with("proof.sh");
                (
                    touched,
                    json!({
                        "schema": SCHEMA,
                        "node": key,
                        "kind": "session",
                        "status": "pass",
                        "commands": [],
                        "log_paths": [],
                        "facts": {
                            "touches_behavior": plan.touches_behavior,
                            "proof_script": if touched { json!(plan.script) } else { Value::Null },
                            "steps": plan.steps,
                        },
                        "why": plan.why,
                    }),
                )
            }
        },
    }
}

/// Node 11: the first look, in the operator's voice, from the evidence on disk. The node's evidence
/// and the verdict the item carries come back together.
async fn draft(
    ctx: &Ctx,
    a: &Args,
    key: &str,
    it: &Item,
    nodes: &[Value],
    files: &str,
    draft_path: &str,
) -> (Value, String) {
    let session = Session::new(draft_brief(a, it, nodes, files, draft_path))
        .answer(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["path", "verdict", "summary", "posted"],
            "properties": {
                "path": { "type": "string" },
                "verdict": { "enum": ["works", "red", "needs-work", "blocked", "info"] },
                "summary": { "type": "string" },
                "posted": { "type": "boolean" },
            },
        }))
        .model(a.model.clone())
        .deadline_s(DRAFT_S);
    match ctx.session(key.to_string(), session).await {
        Err(error) => (
            failed_node(key, "session", &error, &a.out, &a.run),
            "no-draft".to_string(),
        ),
        Ok(answered) => match answered.json::<Draft>() {
            Err(error) => (
                failed_node(key, "session", &error, &a.out, &a.run),
                "no-draft".to_string(),
            ),
            Ok(drafted) => {
                // A session that posted has broken the one rule this loop keeps for the operator's
                // name. It is refused where it stands, and the run says so.
                if drafted.posted {
                    return (
                        json!({
                            "schema": SCHEMA,
                            "node": key,
                            "kind": "session",
                            "status": "refused",
                            "commands": [],
                            "log_paths": [],
                            "why": format!(
                                "the session says it posted to GitHub. This loop never posts: the \
                                 draft is the operator's to post. {}",
                                drafted.summary
                            ),
                        }),
                        "no-draft".to_string(),
                    );
                }
                (
                    json!({
                        "schema": SCHEMA,
                        "node": key,
                        "kind": "session",
                        "status": "pass",
                        "commands": [],
                        "log_paths": [],
                        "verdict": drafted.verdict,
                        "facts": {
                            "claimed_path": drafted.path,
                            "summary": drafted.summary,
                            "posted": false,
                        },
                        "why": "",
                    }),
                    drafted.verdict,
                )
            }
        },
    }
}

/// Node 12: the file, checked. The loop trusts a file it has read, not an answer that says one was
/// written.
async fn check_draft(ctx: &Ctx, a: &Args, key: &str, draft_path: &str, latest_path: &str) -> Value {
    let argv = vec![
        "bash".to_string(),
        format!("{}/review-check.sh", a.bin),
        "--path".to_string(),
        draft_path.to_string(),
        "--latest".to_string(),
        latest_path.to_string(),
        "--out".to_string(),
        a.out.clone(),
        "--run".to_string(),
        a.run.clone(),
        "--node".to_string(),
        slug(key),
        "--node-label".to_string(),
        key.to_string(),
    ];
    run(ctx, key, argv, CHECK_S, true).await
}

/// Node 13: one row in front of the operator. There is no `decision` wait in the store yet, so this
/// goes through a session, which owns the board tool: it writes the row with an operator wait on it
/// and answers with what the row said. `docs/design/knative-pr-loop.md` says what changes when a
/// decision kind lands.
async fn decision(
    ctx: &Ctx,
    a: &Args,
    key: &str,
    it: &Item,
    tag: &str,
    draft_path: &str,
    have_draft: bool,
    nodes: &[Value],
) -> (Value, Value) {
    let row = format!(
        "{tag} #{} {}: post the draft, hold it, or ask the author for tests?",
        it.number, it.title
    );
    let have_draft = if have_draft {
        format!("written and checked, at {draft_path}")
    } else {
        format!("NOT written where it should be: {draft_path}")
    };
    let session = Session::new(decision_brief(a, it, tag, &have_draft, nodes, &row))
        .answer(json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["asked", "row", "question"],
            "properties": {
                "asked": { "type": "boolean" },
                "row": { "type": "string" },
                "question": { "type": "string" },
                "reply": { "type": "string" },
            },
        }))
        .model(a.model.clone())
        .deadline_s(DECISION_S);
    match ctx.session(key.to_string(), session).await {
        Err(error) => {
            let ev = failed_node(key, "session", &error, &a.out, &a.run);
            (ev.clone(), json!({ "asked": false, "why": ev["why"] }))
        }
        Ok(answered) => {
            let who = json!({ "session": answered.session(), "model": answered.model() });
            match answered.json::<Decision>() {
                Err(error) => {
                    let ev = failed_node(key, "session", &error, &a.out, &a.run);
                    (ev.clone(), json!({ "asked": false, "why": ev["why"] }))
                }
                Ok(asked) => {
                    let inner = json!({
                        "asked": asked.asked,
                        "row": asked.row,
                        "question": asked.question,
                        "reply": asked.reply,
                        "session": who,
                    });
                    (
                        json!({
                            "schema": SCHEMA,
                            "node": key,
                            "kind": "session",
                            "status": if asked.asked { "pass" } else { "failed" },
                            "commands": [],
                            "log_paths": [],
                            "why": if asked.asked {
                                "".to_string()
                            } else {
                                "the session did not put the row on its board".to_string()
                            },
                            "facts": { "row": asked.row },
                        }),
                        inner,
                    )
                }
            }
        }
    }
}

/// Node 14: the head is reviewed. Only the script writes the state file, so the format of it is in
/// one place.
async fn mark(ctx: &Ctx, a: &Args, key: &str, it: &Item) -> Value {
    let argv = vec![
        "bash".to_string(),
        format!("{}/intake.sh", a.bin),
        "mark".to_string(),
        "--state".to_string(),
        a.state.clone(),
        "--out".to_string(),
        a.out.clone(),
        "--run".to_string(),
        a.run.clone(),
        "--node".to_string(),
        slug(key),
        "--node-label".to_string(),
        key.to_string(),
        "--key".to_string(),
        format!("{}#{}", it.repo, it.number),
        "--sha".to_string(),
        it.head.clone(),
    ];
    run(ctx, key, argv, CHECK_S, true).await
}

/// The host's own reason for a step that never reached a result, word for word. `Error` has no
/// `Display` for `ErrorKind`, so the two variants are rendered here rather than formatted.
fn error_words(error: &Error) -> String {
    match error {
        Error::Step { error, .. } => format!("{}: {}", error.error.words(), error.why),
        Error::Own(why) => why.clone(),
    }
}

/// One command step, and what it left behind. The script's own JSON is the evidence; the host's
/// exit code and elapsed time are merged into it, because the host is the one that knows them.
async fn run(ctx: &Ctx, key: &str, argv: Vec<String>, deadline_s: u32, idempotent: bool) -> Value {
    let mut cmd = Command::new(argv.clone()).deadline_s(deadline_s);
    if idempotent {
        cmd = cmd.idempotent();
    }
    let shown = argv.join(" ");
    match ctx.run(key.to_string(), cmd).await {
        Err(error) => json!({
            "schema": SCHEMA,
            "node": key,
            "kind": "command",
            "status": "failed",
            "commands": [{ "argv": shown, "exit": null, "elapsed_ms": 0 }],
            "log_paths": [],
            "why": error_words(&error),
        }),
        Ok(ran) => {
            let exit = ran.result.exit;
            let elapsed_ms = ran.result.elapsed_ms;
            let tail = short(ran.result.stderr_tail.trim());
            let parsed = if ran.result.truncated {
                None
            } else {
                serde_json::from_str::<Value>(ran.result.stdout.trim()).ok()
            };
            let mut ev = match parsed {
                Some(ev) if ev.is_object() => ev,
                _ => json!({
                    "schema": SCHEMA,
                    "node": key,
                    "kind": "command",
                    "status": if exit == 0 { "pass" } else { "fail" },
                    "commands": [{ "argv": shown, "exit": exit, "elapsed_ms": elapsed_ms }],
                    "log_paths": [],
                    "why": if ran.result.truncated {
                        "wrote more than the host carries".to_string()
                    } else if exit == 0 {
                        format!("did not answer with one JSON object: {}", short(ran.result.stdout.trim()))
                    } else {
                        tail.clone()
                    },
                }),
            };
            if let Some(m) = ev.as_object_mut() {
                m.insert("node".to_string(), json!(key));
                m.entry("kind").or_insert(json!("command"));
                m.entry("status").or_insert(if exit == 0 {
                    json!("pass")
                } else {
                    json!("fail")
                });
                m.insert("exit".to_string(), json!(exit));
                m.insert("elapsed_ms".to_string(), json!(elapsed_ms));
                m.entry("commands").or_insert_with(|| json!([]));
                m.entry("log_paths").or_insert_with(|| json!([]));
                m.entry("facts").or_insert_with(|| json!({}));
                m.entry("why").or_insert_with(|| json!(""));
                if exit != 0 && m["why"].as_str().unwrap_or("").is_empty() {
                    m.insert("why".to_string(), json!(tail.clone()));
                }
            }
            ev
        }
    }
}

/// A session step that could not be answered: the host's own reason, kept word for word.
fn failed_node(key: &str, kind: &str, error: &Error, out: &str, run_id: &str) -> Value {
    let why = error_words(error);
    json!({
        "schema": SCHEMA,
        "node": key,
        "kind": kind,
        "status": "failed",
        "commands": [],
        "log_paths": [],
        "evidence_path": format!("{out}/{run_id}/{}.json", slug(key)),
        "why": why,
    })
}

/// A command whose whole output is the answer rather than a JSON object: `gh`'s read verbs. The
/// evidence is built here, and the text comes back with it for the briefs to carry.
async fn run_text(ctx: &Ctx, key: &str, argv: Vec<String>, deadline_s: u32) -> (Value, String) {
    let shown = argv.join(" ");
    match ctx
        .run(
            key.to_string(),
            Command::new(argv).deadline_s(deadline_s).idempotent(),
        )
        .await
    {
        Err(error) => (
            json!({
                "schema": SCHEMA,
                "node": key,
                "kind": "command",
                "status": "failed",
                "commands": [{ "argv": shown, "exit": null, "elapsed_ms": 0 }],
                "log_paths": [],
                "facts": {},
                "why": error_words(&error),
            }),
            String::new(),
        ),
        Ok(ran) => {
            let exit = ran.result.exit;
            let tail = short(ran.result.stderr_tail.trim());
            let text = if ran.result.truncated {
                String::new()
            } else {
                ran.result.stdout.trim().to_string()
            };
            let why = if ran.result.truncated {
                "wrote more than the host carries; the step's own folder has the rest".to_string()
            } else if exit == 0 {
                String::new()
            } else {
                tail
            };
            (
                json!({
                    "schema": SCHEMA,
                    "node": key,
                    "kind": "command",
                    "status": if exit == 0 { "pass" } else { "fail" },
                    "commands": [{ "argv": shown, "exit": exit, "elapsed_ms": ran.result.elapsed_ms }],
                    "log_paths": [],
                    "exit": exit,
                    "elapsed_ms": ran.result.elapsed_ms,
                    "facts": {},
                    "why": why,
                }),
                text,
            )
        }
    }
}

/// The brief for node 6. It decides one thing and writes one file, and it does neither here.
fn proof_plan_brief(
    a: &Args,
    it: &Item,
    nodes: &[Value],
    files: &str,
    proof_script: &str,
) -> String {
    format!(
        "LOOP_ROLE: proof-plan
proof script: {proof_script}

You are one node of `knative-pr-loop`: the node that decides whether a pull request changes
behaviour a running broker, source or trigger can be *observed* doing, and what would show it.

Repo:  {repo}
PR:    #{number} {title} by {author}
Head:  {head}

## Files the pull request changes
{files}

## What the loop has already run
{nodes}

## What to do
Read the diff (`gh pr diff {number} --repo {repo}`) and, if you need it, the evidence files under
`{out}/{run}/`. Then answer one question: does this change something observable from outside, or is
it a comment, a rename, a test, a dependency bump with no behavioural edge?

If it does, write a proof script at the path above. It runs INSIDE the untrusted VM, after the e2e
node has brought up kind, Eventing, the RabbitMQ operator and this pull request's broker, with
`kubectl`, `ko`, `docker` and the tree at `/src`. It must be self-contained, must print what it
checked, and must exit non-zero when the behaviour it claims is absent. Keep it under a hundred
lines: a proof a reviewer cannot read in a minute proves nothing.

Do not build, test or run anything from the pull request's tree. This host is not where PR code
runs, and the VM is not up yet.

Write only that one file. Answer with `touches_behavior`, a `why` of two sentences, the `steps` a
person would check by hand, and the `script` path exactly as it is above.",
        repo = it.repo,
        number = it.number,
        title = it.title,
        author = it.author,
        head = it.head,
        files = files_for_brief(files),
        nodes = node_lines(nodes, &a.checkout),
        out = a.out,
        run = a.run,
    )
}

/// The brief for node 10. The voice rules are the operator's, and they are here rather than in a
/// session's memory so the review reads the same whoever answers.
fn draft_brief(a: &Args, it: &Item, nodes: &[Value], files: &str, draft_path: &str) -> String {
    let failed: Vec<String> = nodes
        .iter()
        .filter(|n| {
            matches!(
                n["status"].as_str(),
                Some("fail") | Some("failed") | Some("refused") | Some("skipped") | Some("missing")
            )
        })
        .map(|n| {
            format!(
                "failed node: {} (status {}, exit {}, why {})",
                n["node"].as_str().unwrap_or("?"),
                n["status"].as_str().unwrap_or("?"),
                n["exit"],
                short(n["why"].as_str().unwrap_or("")).replace(&a.checkout, "<checkout>")
            )
        })
        .collect();
    format!(
        "LOOP_ROLE: draft
draft file: {draft_path}

You are one node of `knative-pr-loop`: the node that writes a first look at {what}, in the
operator's voice, from evidence that is already on disk.

Repo:  {repo}
{kind_cap}:    #{number} {title} by {author}
Head:  {head}
Url:   {url}

## Draft file
Write the first look to exactly this path, and to nothing else:
{draft_path}

## What the loop ran
{nodes}

{failed}

## Files the pull request changes
{files}

## Rules
- Do not post. Not a comment, not a review, not a label, not a close. `gh` in this run reads; a
  post under the operator's name is theirs to make, off your draft. Answer `posted: false` because
  that is what you did.
- Read only the evidence under `{out}/{run}/`: the JSON of each node and the logs it names. A path
  named in that evidence is a record of what ran somewhere else, not a place to open. Do not read,
  list or search a checkout, a worktree or any tree of this pull request; the claims you make come
  from the evidence and from GitHub reads, and a review that quietly went and read the tree is not
  the review this loop says it ran.
- Do not build, test or run anything from the pull request's tree. That is the untrusted VM's job
  and it is done; what it found is in the evidence files under `{out}/{run}/`.
- Say what did not run and why. A review that hides a skipped stage is worse than no review.

## Voice
Terse. No em dashes. Plain sentences, and file:line for every claim about the code. Regarding x,
I'm thinking y, when you are asking rather than telling. Structure: a first-look line, what the
change is, correctness, tests, what CI says, and a verdict on one line: works, red, needs-work, or
blocked.

Answer with `path`, `verdict` (works, red, needs-work, blocked, info), a one-line `summary`, and
`posted`.",
        what = if it.kind == "pr" {
            format!("pull request #{}", it.number)
        } else {
            format!("issue #{}", it.number)
        },
        repo = it.repo,
        kind_cap = if it.kind == "pr" { "PR" } else { "Issue" },
        number = it.number,
        title = it.title,
        author = it.author,
        head = it.head,
        url = it.url,
        draft_path = draft_path,
        nodes = node_lines(nodes, &a.checkout),
        failed = if failed.is_empty() {
            "Nothing went wrong on the chain.".to_string()
        } else {
            failed.join("\n")
        },
        files = files_for_brief(files),
        out = a.out,
        run = a.run,
    )
}

/// The brief for node 12. The operator is the only one who decides what a draft becomes.
fn decision_brief(
    a: &Args,
    it: &Item,
    tag: &str,
    have_draft: &str,
    nodes: &[Value],
    row: &str,
) -> String {
    format!(
        "LOOP_ROLE: decision
decision row: {row}

You are one node of `knative-pr-loop`: the node that puts a finished draft in front of the operator
and asks what becomes of it. The loop does not post, and neither do you.

Repo:  {repo}
Item:  {tag} ({kind})
Draft: {have_draft}

## What the loop ran
{nodes}

## What to do
Put exactly one row on your own board, with an operator wait on it, in these words:

  {row}

Use the board tool for it: write the row, then wait on it with the question and these options:
post the draft, hold it, ask the author for tests. When the operator answers, report their answer.

Do not post anything to GitHub, do not edit the draft, and do not answer the row yourself.

Answer with `asked` (whether the row went up), `row` (exactly the text above), `question` (what you
put in front of the operator) and `reply` (what they said, or empty if they have not yet).

The node that writes the draft is the one that owns its words; if the draft is missing or was
refused, say so in the question, because that is what the operator has to decide about.
`{out}/{run}/` holds every node's evidence.",
        repo = it.repo,
        tag = tag,
        kind = it.kind,
        have_draft = have_draft,
        nodes = node_lines(nodes, &a.checkout),
        row = row,
        out = a.out,
        run = a.run,
    )
}

/// One line per node, for a brief: the key, what it said, and the kernel it said it on.
///
/// The checkout's path is masked to `<checkout>`. A session that reads a path out of this list and
/// opens the tree under it is reading the pull request's code on this host, which is the one thing
/// the loop's rule forbids; the path is a record of what ran, not a place to look.
fn node_lines(nodes: &[Value], checkout: &str) -> String {
    if nodes.is_empty() {
        return "(nothing yet)".to_string();
    }
    nodes
        .iter()
        .map(|n| {
            let mut line = format!(
                "- {}: {}",
                n["node"].as_str().unwrap_or("?"),
                n["status"].as_str().unwrap_or("?")
            );
            if let Some(k) = n["kernel_release"].as_str() {
                line.push_str(&format!(", kernel {k}"));
            }
            if let Some(why) = n["why"].as_str() {
                if !why.is_empty() {
                    line.push_str(&format!(", why: {}", short(why)));
                }
            }
            line.replace(checkout, "<checkout>")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Text for a brief, kept to a size a session can read.
fn short(text: &str) -> String {
    const MAX: usize = 600;
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    let mut kept: String = text.chars().take(MAX).collect();
    kept.push_str(" ...");
    kept
}

/// A list of files for a brief, with the blank lines gone and a word for an empty diff.
fn files_for_brief(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return "(none)".to_string();
    }
    lines.join("\n")
}

/// A node key as a file name: `unit eventing-rabbitmq#1807` becomes `unit-eventing-rabbitmq-1807`.
fn slug(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c == ' ' || c == '#' {
                '-'
            } else if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
struct Item {
    repo: String,
    number: u64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    head: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    seen: String,
}

impl Item {
    /// What a node key calls this item: `eventing-rabbitmq#1807`.
    fn tag(&self) -> String {
        format!("{}#{}", self.tail(), self.number)
    }

    /// The repository without its owner, which is what a worktree and a draft file are named for.
    fn tail(&self) -> String {
        self.repo
            .rsplit('/')
            .next()
            .unwrap_or(&self.repo)
            .to_string()
    }
}

#[derive(Debug, Deserialize)]
struct ProofPlan {
    touches_behavior: bool,
    #[serde(default)]
    why: String,
    #[serde(default)]
    steps: Vec<Value>,
    #[serde(default)]
    script: String,
}

#[derive(Debug, Deserialize)]
struct Draft {
    /// Where the session says it wrote the draft. The loop checks the path it asked for, not this.
    path: String,
    verdict: String,
    summary: String,
    #[serde(default)]
    posted: bool,
}

#[derive(Debug, Deserialize)]
struct Decision {
    asked: bool,
    row: String,
    question: String,
    #[serde(default)]
    reply: String,
}
