//! branch-triage: the reviews the branch ledger is waiting for, done by sessions of their own.
//!
//! ```text
//! letibot workflow run branch-triage \
//!   --ledger ~/Projects/hands-off/fleet/branch-ledger/ledger.jsonl \
//!   --repo letibot/letibot --max 3 --model deepseek
//! ```
//!
//! Every unreviewed row of that repository gets one session of its own, and at most `--max` of them
//! are running at a time: the rows are taken in batches, and a batch's verdicts are written back
//! before the next batch starts. `--limit M` stops the run at M rows, which is what a first run
//! wants. `--model` names the door the reviewers answer on and has to be one `[grant] session`
//! names; the default is `deepseek`, which is a cloud door and costs the box nothing but time.
//!
//! The ledger is the record and this is one way of filling it: each row says which run wrote it
//! (`--by workflow:<run id>`), so the session behind a verdict can be opened. The answer's shape is
//! not written here — it is the ledger's own `schema --json`, so the file that is the contract
//! stays the only copy of it.
//!
//! `progress.json` in the run's folder says where each reviewer stands; `letibot workflow watch RUN`
//! draws it in a window. Resume takes up where the run stopped and never asks a session twice. The
//! ledger read is journaled like every other step, so a resumed run works off the rows it saw when
//! it started; rows somebody else reviewed in the meantime are skipped by the *next* run, which
//! reads the ledger again.

use letibot_workflow::export_workflow;
use letibot_workflow::guest::{Command, Ctx, Error, Session};
use serde::Deserialize;
use serde_json::{Value, json};

/// Reviewers one run has in flight when `--max` does not say. A reviewer is a session, and a
/// session is a model's time and this box's attention.
const DEFAULT_MAX: usize = 2;

/// The door a reviewer answers on when `--model` does not say. Cloud, and the operator runs this
/// workflow off-peak.
const DEFAULT_MODEL: &str = "deepseek";

/// How long one row's session has: it reads a checkout and answers, it builds nothing.
const SESSION_S: u32 = 30 * 60;

export_workflow!(branch_triage);

pub async fn branch_triage(ctx: Ctx, args: Vec<String>) -> Result<Value, Error> {
    let plan = plan(&args, &ctx.run_id())?;

    // The shape a reviewer's answer has to be in is the ledger's own, read from the file beside it.
    // It writes nothing, so a run that dies here has cost nothing.
    let doc = ctx
        .run("review-shape", schema_read(&plan).idempotent())
        .await?;
    let shape = review_shape(&doc.text()?)?;

    // One read of the ledger, ordered and cut by the ledger itself so the output fits what the
    // host carries: the rows nobody has reviewed, oldest first and what can still be
    // lost before that.
    let listed = ctx
        .run(
            "list",
            ledger(
                &plan,
                &[
                    "list",
                    "--repo",
                    &plan.repo,
                    "--unreviewed",
                    "--json",
                    "--order",
                    "triage",
                    "--limit",
                    &plan.limit.unwrap_or(LIST_CAP).min(LIST_CAP).to_string(),
                ],
            )
            .idempotent(),
        )
        .await?;
    let rows = unreviewed(&listed.text()?)?;
    let mut taken: Vec<&Row> = order(&rows);
    if let Some(limit) = plan.limit {
        taken.truncate(limit);
    }
    if taken.is_empty() {
        return Ok(json!({
            "repo": plan.repo,
            "unreviewed": rows.len(),
            "asked": 0,
            "at_once": plan.max,
            "model": plan.model,
            "reviewed": [],
            "skipped": [],
            // Nothing was rebuilt, so there is no md line to report — the same key either way.
            "md": null,
        }));
    }

    let mut written = Vec::new();
    let mut skipped = Vec::new();
    let mut last_md = String::new();

    // `--max` at a time. The host runs no more than eight steps at once in any case, so a larger
    // `--max` is that number: batching is the bound a run may ask for, not a promise it can make.
    for batch in taken.chunks(plan.max) {
        let answers = ctx.all(batch.iter().map(|row| {
            let mut asked = Session::new(brief(row, &plan.repo))
                .answer(shape.clone())
                .deadline_s(SESSION_S);
            if let Some(model) = plan.model.as_deref() {
                asked = asked.model(model);
            }
            ctx.session(format!("read {}", row.id), asked)
        }));
        let answers = answers.await;

        // Each verdict back into the ledger as it arrives, and the md rebuilt after it, so the
        // document a person reads is never a batch behind the record. The writes are one at a time:
        // `ledger.py set` rewrites the file, and two of them beside each other lose one.
        for (row, answer) in batch.iter().zip(answers) {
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
                format!("set {}", row.id),
                ledger(
                    &plan,
                    &[
                        "set",
                        &row.id,
                        "--verdict",
                        &said.verdict,
                        "--reason",
                        &said.reason,
                        "--evidence",
                        &said.evidence,
                        "--by",
                        &plan.by,
                    ],
                )
                .idempotent(),
            )
            .await?;
            let md = ctx
                .run(
                    format!("md {}", row.id),
                    ledger(&plan, &["md", "--repo", &plan.repo]).idempotent(),
                )
                .await?;
            last_md = md.text()?.lines().next().unwrap_or("").trim().to_string();
            written.push(json!({
                "id": row.id,
                "verdict": said.verdict,
                "reason": said.reason,
                "evidence": said.evidence,
                "session": session,
            }));
        }
    }

    Ok(json!({
        "repo": plan.repo,
        "unreviewed": rows.len(),
        "asked": taken.len(),
        "at_once": plan.max,
        "model": plan.model,
        "reviewed": written,
        "skipped": skipped,
        "md": last_md,
    }))
}

/// Where the ledger is and how far this run goes.
struct Plan {
    dir: String,
    script: String,
    repo: String,
    /// Reviewers at a time, not rows in total: `--limit` is the total.
    max: usize,
    limit: Option<usize>,
    model: Option<String>,
    by: String,
}

/// The arguments, or why the run cannot start. Every word is checked before anything is asked for,
/// so a typo costs no session.

/// The most rows one run reads; a whole repo's ledger is more than the host carries.
const LIST_CAP: usize = 200;
fn plan(args: &[String], run_id: &str) -> Result<Plan, Error> {
    let wrong = |why: String| Error::failed(why);
    let value = |args: &[String], i: usize, flag: &str| -> Result<String, Error> {
        args.get(i)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && !v.starts_with("--"))
            .ok_or_else(|| wrong(format!("`{flag}` has no value")))
    };
    let mut ledger = None;
    let mut repo = None;
    let mut max = DEFAULT_MAX;
    let mut limit = None;
    let mut model = Some(DEFAULT_MODEL.to_string());
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].trim();
        if !matches!(
            flag,
            "--ledger" | "--repo" | "--model" | "--max" | "--limit"
        ) {
            return Err(wrong(format!(
                "`{flag}` is not a word of this workflow: it takes --ledger, --repo, --max, \
                 --limit and --model"
            )));
        }
        let text = value(args, i + 1, flag)?;
        i += 2;
        match flag {
            "--ledger" => ledger = Some(text),
            "--repo" => repo = Some(text),
            "--model" => model = Some(text),
            "--max" => {
                max = text
                    .parse::<usize>()
                    .map_err(|_| wrong(format!("`{text}` is not a number of reviewers at once")))?;
            }
            "--limit" => {
                limit = Some(
                    text.parse::<usize>()
                        .map_err(|_| wrong(format!("`{text}` is not a number of rows")))?,
                );
            }
            _ => {}
        }
    }
    if max == 0 {
        return Err(wrong("--max is 0: no reviewer would run".into()));
    }
    if limit == Some(0) {
        return Err(wrong("--limit is 0: no row would be read".into()));
    }
    let repo = repo.ok_or_else(|| {
        wrong("no --repo: name the repository's label, e.g. --repo letibot/letibot".into())
    })?;
    // `--ledger` names the ledger file, because that is the file a person points at; the script and
    // the schema live beside it. A folder is accepted for the same reason.
    let asked = ledger.ok_or_else(|| {
        wrong(
            "no --ledger: name the ledger file, e.g. --ledger ~/…/branch-ledger/ledger.jsonl"
                .into(),
        )
    })?;
    let dir = if asked.ends_with(".jsonl") {
        asked
            .rsplit_once('/')
            .map_or_else(|| ".".to_string(), |(head, _)| head.to_string())
    } else {
        asked.trim_end_matches('/').to_string()
    };
    let dir = if dir.is_empty() { "/".to_string() } else { dir };
    Ok(Plan {
        script: format!("{dir}/ledger.py"),
        by: format!("workflow:{run_id}"),
        dir,
        repo,
        max,
        limit,
        model,
    })
}

/// A `python3 <ledger>/ledger.py …`, run in the ledger's own folder, where its file is.
fn ledger(plan: &Plan, words: &[&str]) -> Command {
    Command::new(
        std::iter::once("python3")
            .chain(std::iter::once(plan.script.as_str()))
            .chain(words.iter().copied()),
    )
    .dir(plan.dir.clone())
    .deadline_s(120)
}

/// The whole schema document, printed by the ledger's own command. The contract is the file beside
/// the ledger; this is the read the ledger offers for it, so the shape cannot drift from what
/// `ledger.py set` writes.
fn schema_read(plan: &Plan) -> Command {
    ledger(plan, &["schema", "--json"])
}

/// The review shape out of that document, as a schema this host checks: a `$ref` into its own
/// `$defs`, which the host resolves. `reviewed_by` and `reviewed_at` stop being required, because
/// those two are the ledger's to write — `set --by` names who decided, and its own clock says when.
/// A reviewer that answers them anyway is not the record.
fn review_shape(text: &str) -> Result<Value, Error> {
    let doc: Value = serde_json::from_str(text.trim()).map_err(|e| {
        Error::Own(format!(
            "the ledger's schema is not the JSON I read it as: {e}"
        ))
    })?;
    let mut defs = match doc.get("$defs") {
        Some(defs) => defs.clone(),
        None => {
            return Err(Error::Own(
                "the ledger's schema has no `$defs`, so it has no review shape to check an answer \
                 against"
                    .into(),
            ));
        }
    };
    let review = match defs.get_mut("review").and_then(Value::as_object_mut) {
        Some(review) => review,
        None => {
            return Err(Error::Own(
                "the ledger's schema has no `$defs.review`: the answer has no shape to be checked \
                 against"
                    .into(),
            ));
        }
    };
    if let Some(required) = review.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|name| !matches!(name.as_str(), Some("reviewed_by") | Some("reviewed_at")));
    }
    Ok(json!({ "$defs": defs, "$ref": "#/$defs/review" }))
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
         id: {id}\nkind: {kind}\nref: {branch}\nhead: {sha}\nnewest commit: {newest}\nclass: {class}\n\
         commits not in the trunk: {ahead}\npushed where: {pushed}\ncheckout: {path}\n\n\
         subjects the scan kept:\n{subjects}\n\n\
         Read it in the checkout above rather than from the row alone — the row is a scan's summary \
         and can be out of date: `git -C {path} log --oneline origin/main..{branch}` for what is not \
         in the trunk, and the trunk's own log for whether that work landed some other way. \
         Read-only: change nothing.\n\n\
         Decide one verdict: `landed` (the work is in the trunk), `superseded` (something else \
         replaced it), `keep` (worth reviewing or landing as it is), `salvage` (the work is worth \
         taking, the branch is not), `drop` (it is nothing). `stale` and `no longer relevant` are \
         not verdicts: say what happened to the work. The reason is read years from now by someone \
         who has not seen this branch, and the evidence names what you checked — a sha, a subject, \
         a PR, a session id.\n\n\
         Your entire final message is one JSON object and nothing else — no prose, no code fence:\n\
         {{\"verdict\": \"…\", \"reason\": \"…\", \"evidence\": \"…\"}}",
        id = row.id,
        kind = row.kind,
        branch = row.r#ref,
        sha = row.sha,
        newest = row.newest_date,
        class = row.scan_class,
        ahead = row.unlanded_by_subject,
        pushed = pushed,
        path = row.repo_path,
        subjects = subjects,
    )
}

/// One row, as far as this workflow reads it. The rest is the ledger's and goes back untouched.
///
/// Three of these the ledger writes as `null` for some kinds of row — a worktree has no ref and no
/// newest date, a stash no subject count — and `#[serde(default)]` alone does not cover a null that
/// is there. It reads as the empty value: the null is the scan's honest answer, and the row is still
/// a row that wants a review.
#[derive(Debug, Deserialize)]
struct Row {
    id: String,
    #[serde(default)]
    repo_path: String,
    #[serde(default)]
    kind: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    r#ref: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    scan_class: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    newest_date: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    unlanded_by_subject: u32,
    #[serde(default)]
    subjects: Vec<String>,
    #[serde(default)]
    pushed_where: Vec<String>,
}

/// A field the ledger may print as `null`, read as its empty value rather than failing the whole
/// list: one worktree row with no ref would otherwise stop a run before it reviewed anything.
fn null_is_empty<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// What a session answered. The ledger's own shape already refused anything else, and
/// `reviewed_by`/`reviewed_at` are the ledger's to fill, so what is here is what a reviewer decides.
#[derive(Debug, Deserialize)]
struct Review {
    verdict: String,
    reason: String,
    #[serde(default)]
    evidence: String,
}
