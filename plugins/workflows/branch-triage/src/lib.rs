//! branch-triage: the reviews the branch ledger is waiting for, done by sessions of their own.
//!
//! Four moves, in order: ask the ledger which rows of one repository nobody has reviewed; read each
//! one in a session; write each verdict back under this run's own name; rebuild the md a person
//! reads. The ledger stays the record. This is one way of filling it, and every row it touched says
//! which run wrote it, so the session behind a verdict can be opened.
//!
//! ```text
//! letibot workflow run branch-triage.wasm <LEDGER_DIR> <REPO> [MAX] [MODEL]
//! ```
//!
//! `LEDGER_DIR` is the folder holding `ledger.py`; the ledger file is beside it, where the script
//! keeps it. `MAX` is 4 when not given, because every row is a session and a session costs. `MODEL`
//! names the door the sessions answer on and has to be one `[grant] session` names; absent, the
//! box's own default answers.

use letibot_workflow::export_workflow;
use letibot_workflow::guest::{Answered, Command, Ctx, Error, Session};
use serde::Deserialize;
use serde_json::{Value, json};

/// Rows one run takes when the arguments do not say.
const DEFAULT_MAX: usize = 4;

/// The verdicts the ledger accepts, and the only ones a session may answer with.
const VERDICTS: &[&str] = &["landed", "superseded", "keep", "salvage", "drop"];

/// How long one row's session has: it reads a checkout and answers, it does not build anything.
const SESSION_S: u32 = 30 * 60;

export_workflow!(branch_triage);

pub async fn branch_triage(ctx: Ctx, args: Vec<String>) -> Result<Value, Error> {
    let plan = plan(&args, ctx.run_id())?;

    // One read of the ledger. It writes nothing, so a run that dies here has cost nothing and can
    // simply be started again.
    let listed = ctx
        .run(
            "list",
            ledger(
                &plan,
                &["list", "--repo", &plan.repo, "--unreviewed", "--json"],
            )
            .idempotent(),
        )
        .await?;
    let rows = unreviewed(&listed.text()?)?;
    let taken: Vec<&Row> = order(&rows).into_iter().take(plan.max).collect();

    // One session per row, all asked before any is waited on, so they run beside each other up to
    // what the host runs at once. The host never asks a session twice: what it reads back is the
    // answer, or the fact that none came.
    let answers = ctx
        .all(taken.iter().map(|row| {
            let mut asked = Session::new(brief(row, &plan.repo))
                .answer(shape())
                .deadline_s(SESSION_S);
            if let Some(model) = &plan.model {
                asked = asked.model(model);
            }
            ctx.session(format!("read {}", row.name()), asked)
        }))
        .await;

    // Each verdict back into the ledger, under this run's name so the row can be traced to the
    // session that gave it. A row whose session failed stays unreviewed and is named in the result:
    // the next run takes it again. The write is idempotent — the same verdict twice is the row.
    let mut written = Vec::new();
    let mut skipped = Vec::new();
    for (row, answer) in taken.iter().zip(answers) {
        let (said, session) = match answer {
            Ok(answered) => {
                let session = answered.session().to_string();
                match answered.json::<Review>() {
                    Ok(said) => (said, session),
                    Err(why) => {
                        skipped.push(json!({"id": row.id, "why": why.to_string()}));
                        continue;
                    }
                }
            }
            Err(why) => {
                skipped.push(json!({"id": row.id, "why": why.to_string()}));
                continue;
            }
        };
        ctx.run(
            format!("set {}", row.name()),
            ledger(
                &plan,
                &[
                    "set",
                    &row.id,
                    "--verdict",
                    &said.verdict,
                    "--reason",
                    &said.reason,
                    "--by",
                    &plan.by,
                ],
            )
            .idempotent(),
        )
        .await?;
        written.push(json!({
            "id": row.id,
            "verdict": said.verdict,
            "reason": said.reason,
            "session": session,
        }));
    }

    // The md is rebuilt once, at the end, from the rows: it is what a person reads, and it is the
    // ledger's own rendering, not this run's.
    let md = ctx
        .run(
            "md",
            ledger(&plan, &["md", "--repo", &plan.repo]).idempotent(),
        )
        .await?;

    Ok(json!({
        "reviewed": written,
        "skipped": skipped,
        "md": md.text()?.lines().next().unwrap_or("").trim(),
    }))
}

/// Where the ledger is and how far this run goes.
struct Plan {
    dir: String,
    script: String,
    repo: String,
    max: usize,
    model: Option<String>,
    by: String,
}

/// The arguments, or why the run cannot start. Both are said before anything is asked for, so a
/// typo costs a step at most.
fn plan(args: &[String], run_id: &str) -> Result<Plan, Error> {
    let wrong = |why: String| Error::Workflow {
        key: "args".into(),
        why,
    };
    let dir = args
        .first()
        .map(|d| d.trim().trim_end_matches('/').to_string())
        .filter(|d| !d.is_empty())
        .ok_or_else(|| {
            wrong("no ledger folder: the first argument is the folder that holds ledger.py".into())
        })?;
    let repo = args
        .get(1)
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .map(String::from)
        .ok_or_else(|| {
            wrong("no repository: the second argument is its label, e.g. letibot/letibot".into())
        })?;
    let max = match args.get(2).map(|m| m.trim()) {
        None | Some("") => DEFAULT_MAX,
        Some(text) => text
            .parse::<usize>()
            .map_err(|_| wrong(format!("`{text}` is not a number of rows to take")))?,
    };
    if max == 0 {
        return Err(wrong("MAX is 0: no row would be read".into()));
    }
    let model = args
        .get(3)
        .map(|m| m.trim())
        .filter(|m| !m.is_empty())
        .map(String::from);
    Ok(Plan {
        script: format!("{dir}/ledger.py"),
        by: format!("workflow:{run_id}"),
        dir,
        repo,
        max,
        model,
    })
}

/// A `python3 <LEDGER_DIR>/ledger.py …`, run in the ledger's own folder, where its file is.
fn ledger(plan: &Plan, words: &[&str]) -> Command {
    Command::new(
        std::iter::once("python3")
            .chain(std::iter::once(plan.script.as_str()))
            .chain(words.iter().copied()),
    )
    .dir(plan.dir.clone())
    .deadline_s(120)
}

/// The rows `ledger.py list --json` printed. A line that is not a row is said so rather than
/// skipped: the ledger's shape is this workflow's contract, and a silent skip hides its change.
fn unreviewed(text: &str) -> Result<Vec<Row>, Error> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<Row>(line).map_err(|e| {
                Error::Own(format!(
                    "the ledger printed a line that is not a row I read: {e}"
                ))
            })
        })
        .collect()
}

/// The order a run spends its sessions in: what can still be lost first, then the oldest row.
fn order(rows: &[Row]) -> Vec<&Row> {
    let mut taken: Vec<&Row> = rows.iter().collect();
    taken.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then(a.newest_date.cmp(&b.newest_date))
    });
    taken
}

fn rank(row: &Row) -> u8 {
    if row.scan_class == "LOST RISK" { 0 } else { 1 }
}

/// What a session is told. In one place, because every row is read by the same rules and a rule
/// written in two places is two rules.
fn brief(row: &Row, repo: &str) -> String {
    let subjects = if row.subjects.is_empty() {
        "none the scan kept".to_string()
    } else {
        row.subjects
            .iter()
            .map(|s| format!("- {s}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let pushed = if row.pushed_where.is_empty() {
        "nowhere".to_string()
    } else {
        row.pushed_where.join(", ")
    };
    format!(
        "Review one row of the branch ledger for {repo}, and say what should happen to it.\n\n\
         id: {id}\nkind: {kind}\nref: {ref}\nhead: {sha}\nnewest commit: {newest}\nclass: {class}\n\
         commits not in the trunk: {ahead}\npushed where: {pushed}\ncheckout: {path}\n\n\
         subjects the scan kept:\n{subjects}\n\n\
         Read it in the checkout above rather than from the row alone — the row is a scan's summary \
         and can be out of date: `git -C {path} log --oneline origin/main..{ref}` for what is not in \
         the trunk, and the trunk's own log for whether that work landed some other way.\n\n\
         Answer with `verdict`, `reason` and `evidence`. The verdict is one of: `landed` (the work \
         is in the trunk), `superseded` (something else replaced it), `keep` (worth reviewing or \
         landing as it is), `salvage` (the work is worth taking, the branch is not), `drop` (it is \
         nothing). `stale` and `no longer relevant` are not verdicts: say what happened to the work. \
         The reason is read years from now by someone who has not seen this branch, and the evidence \
         names what you checked — a sha, a subject, a PR, a session id.",
        id = row.id,
        kind = row.kind,
        ref = row.r#ref,
        sha = row.sha,
        newest = row.newest_date,
        class = row.scan_class,
        ahead = row.unlanded_by_subject,
        pushed = pushed,
        path = row.repo_path,
        subjects = subjects,
    )
}

/// The shape a session must answer in. The host checks it before the workflow sees the answer, so a
/// wrong shape is a failed step and the row is left for the next run.
fn shape() -> Value {
    json!({
        "type": "object",
        "required": ["verdict", "reason", "evidence"],
        "properties": {
            "verdict": { "type": "string", "enum": VERDICTS },
            "reason": { "type": "string", "description": "what happened to the work, in the ledger's voice" },
            "evidence": { "type": "string", "description": "the sha, subject, PR or session it was checked against" },
        },
    })
}

/// One row, as far as this workflow reads it. The rest is the ledger's and goes back untouched.
#[derive(Debug, Deserialize)]
struct Row {
    id: String,
    #[serde(default)]
    repo_path: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    r#ref: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    scan_class: String,
    #[serde(default)]
    newest_date: String,
    #[serde(default)]
    unlanded_by_subject: u32,
    #[serde(default)]
    subjects: Vec<String>,
    #[serde(default)]
    pushed_where: Vec<String>,
}

impl Row {
    /// The row's own name for a step key: what it is, not the ledger's whole id.
    fn name(&self) -> String {
        if self.r#ref.is_empty() {
            self.id.rsplit(':').next().unwrap_or(&self.id).to_string()
        } else {
            self.r#ref.clone()
        }
    }
}

/// What a session answered. The schema already refused anything else.
#[derive(Debug, Deserialize)]
struct Review {
    verdict: String,
    reason: String,
    #[serde(default)]
    evidence: String,
}
