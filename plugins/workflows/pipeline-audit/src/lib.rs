//! pipeline-audit: a system-decomposition audit folder, run as a workflow.
//!
//! ```text
//! letibot workflow run pipeline-audit --audit ~/…/designs/pipeline-memory --max 4 --model deepseek
//! ```
//!
//! The folder is the contract and this is one way of walking it: `stages.json` names the stages and
//! the brief a stage agent is given, `stage.schema.json` the shape its report must be in,
//! `clusters.json` the code areas the suspects are fixed in, `fix.schema.json` the shape a fix
//! report must be in, and `publish.sh` rebuilds and republishes the page. Every stage that is not a
//! context node gets one session of its own, at most `--max` at a time; the suspects those sessions
//! answer with are gathered into the clusters that name their stage; each cluster with suspects
//! gets one fix session; `publish.sh` runs last, once.
//!
//! The sessions write the files (`<id>/stage.json`, `<id>/notes.md`, `<cluster>/fix.json`), because
//! the page reads the files and the workflow can ask for nothing but commands and sessions. What
//! the workflow keeps is the answer's shape: the host checks it before the workflow sees it, and a
//! report that does not arrive in its shape is named in the result, not asked again.
//!
//! Resume is the journal's: a step that finished is replayed, never run twice. A second `run` is a
//! second pass over the folder and asks its sessions again; the run to take up again is `resume`.

use letibot_workflow::export_workflow;
use letibot_workflow::guest::{Command, Ctx, Error, Ran, Session};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

/// Sessions one run has in flight when `--max` does not say. The host runs no more than eight in
/// any case: this is the bound a run asks for, and an audit's stage agents take ten to forty
/// minutes each.
const DEFAULT_MAX: usize = 4;

/// The door a session answers on when `--model` does not say: a cloud one, which costs the box
/// nothing but time.
const DEFAULT_MODEL: &str = "deepseek";

/// How long one `cat` has: it reads one file.
const READ_S: u32 = 60;

/// How long a stage agent has: it reads a stage's code and writes a report, it builds nothing.
const STAGE_S: u32 = 45 * 60;

/// How long a fix agent has: it builds and tests, and a build takes the time a build takes.
const FIX_S: u32 = 4 * 3600;

/// How long `publish.sh` has: it runs the progress writers, builds the page and posts it.
const PUBLISH_S: u32 = 600;

/// The four files of the folder this run reads, in the order it reads them.
const FILES: [&str; 4] = [
    "stages.json",
    "stage.schema.json",
    "clusters.json",
    "fix.schema.json",
];

export_workflow!(pipeline_audit);

pub async fn pipeline_audit(ctx: Ctx, args: Vec<String>) -> Result<Value, Error> {
    let plan = plan(&args)?;
    let run_id = ctx.run_id();

    // The four contract files, asked for together: they write nothing, so a run that dies here has
    // cost nothing. Each is journaled, so a resumed run works off what it started with.
    let reads = ctx
        .all(FILES.map(|file| ctx.run(format!("read {file}"), read(&plan, file))))
        .await;
    let mut reads = reads.into_iter();
    let stages_text = next_text(&mut reads, "stages.json")?;
    let shape_text = next_text(&mut reads, "stage.schema.json")?;
    // A missing clusters or fix schema is not a failed run: it is an audit with no fix pass, and
    // the result says which file was not there.
    let clusters_text = next_text(&mut reads, "clusters.json");
    let fix_shape_text = next_text(&mut reads, "fix.schema.json");

    let doc: Stages = parse(&stages_text, "stages.json")?;
    if doc.brief_template.trim().is_empty() {
        return Err(Error::failed(
            "stages.json has no `brief_template`: a stage session would be told nothing of its scope",
        ));
    }
    // The host refuses a keyword it does not check, so both shapes are read here, before a session
    // is spent on an answer that could not have been accepted.
    let shape = answer_shape(&shape_text, "stage.schema.json")?;
    let (clusters, clusters_why): (Vec<Cluster>, Option<String>) = match &clusters_text {
        Ok(text) => (parse::<Clusters>(text, "clusters.json")?.clusters, None),
        Err(why) => (Vec::new(), Some(why.to_string())),
    };
    let mut fix_note: Option<String> = None;
    let fix_shape: Option<Value> = if plan.fix {
        if let Some(why) = &clusters_why {
            fix_note = Some(format!("no cluster was asked: {why}"));
            None
        } else {
            match &fix_shape_text {
                Ok(text) => match answer_shape(text, "fix.schema.json") {
                    Ok(shape) => Some(shape),
                    Err(why) => {
                        fix_note = Some(format!("no fix session ran: {why}"));
                        None
                    }
                },
                Err(why) => {
                    fix_note = Some(format!("no fix session ran: fix.schema.json: {why}"));
                    None
                }
            }
        }
    } else {
        None
    };

    let audited: Vec<&Stage> = doc.stages.iter().filter(|s| s.audited).collect();
    let total = audited.len();
    let wanted: Vec<&Stage> = match &plan.only {
        Some(only) => {
            let unknown: Vec<&str> = only
                .iter()
                .filter(|id| !doc.stages.iter().any(|s| s.id.as_str() == id.as_str()))
                .map(|id| id.as_str())
                .collect();
            if !unknown.is_empty() {
                return Err(Error::failed(format!(
                    "no stage `{}` in stages.json: it names {}",
                    unknown.join("`, `"),
                    doc.stages
                        .iter()
                        .map(|s| s.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            audited
                .into_iter()
                .filter(|s| only.iter().any(|id| id.as_str() == s.id.as_str()))
                .collect()
        }
        None => audited,
    };
    let asked_count = wanted.len();

    // One session per audited stage, `--max` at a time: the answers are read back in the order the
    // stages were asked, so a replay asks for the same steps in the same order.
    let mut stages_out: Vec<Value> = Vec::new();
    let mut stage_skipped: Vec<Value> = Vec::new();
    let mut skipped_ids: Vec<String> = Vec::new();
    // What each stage reported, for the clusters to be gathered from.
    let mut reports: Vec<(String, Vec<Suspect>)> = Vec::new();

    for batch in wanted.chunks(plan.max) {
        let answers = ctx
            .all(batch.iter().map(|stage| {
                let mut asked = Session::new(stage_brief(*stage, &doc, &run_id))
                    .answer(shape.clone())
                    .deadline_s(STAGE_S)
                    .dir(plan.dir.clone());
                if let Some(model) = plan.model.as_deref() {
                    asked = asked.model(model);
                }
                ctx.session(format!("stage {}", stage.id), asked)
            }))
            .await;

        for (stage, answer) in batch.iter().zip(answers) {
            let answered = match answer {
                Ok(answered) => answered,
                Err(why) => {
                    stage_skipped.push(json!({"stage": stage.id, "why": why.to_string()}));
                    skipped_ids.push(stage.id.clone());
                    continue;
                }
            };
            let session = answered.session().to_string();
            match answered.json::<Report>() {
                Ok(report) => {
                    let mut entry = json!({
                        "stage": stage.id,
                        "title": stage.title,
                        "session": session,
                        "suspects": report.suspects.len(),
                    });
                    // A report for another stage is still this stage's answer, and worth saying.
                    if !report.stage.is_empty() && report.stage != stage.id {
                        entry["answered_as"] = json!(report.stage);
                    }
                    stages_out.push(entry);
                    reports.push((stage.id.clone(), report.suspects));
                }
                Err(why) => {
                    stage_skipped.push(json!({"stage": stage.id, "why": why.to_string()}));
                    skipped_ids.push(stage.id.clone());
                }
            }
        }
    }

    // What each cluster is handed is the suspects the stage reports it names answered with. A
    // cluster that names no stage, or whose stages never answered, is said rather than run.
    let mut work: Vec<(&Cluster, Vec<(&str, &Suspect)>)> = Vec::new();
    let mut fix_skipped: Vec<Value> = Vec::new();
    if fix_shape.is_some() {
        for cluster in &clusters {
            if cluster.stages.is_empty() {
                fix_skipped.push(json!({
                    "cluster": cluster.id,
                    "why": "names no stage, so no suspect is handed to it",
                }));
                continue;
            }
            let mut suspects: Vec<(&str, &Suspect)> = Vec::new();
            for stage_id in &cluster.stages {
                if let Some((_, list)) = reports
                    .iter()
                    .find(|(id, _)| id.as_str() == stage_id.as_str())
                {
                    suspects.extend(list.iter().map(|s| (stage_id.as_str(), s)));
                }
            }
            if suspects.is_empty() {
                let refused: Vec<&str> = cluster
                    .stages
                    .iter()
                    .filter(|id| skipped_ids.contains(*id))
                    .map(|id| id.as_str())
                    .collect();
                let why = if refused.is_empty() {
                    "no suspect from its stage reports".to_string()
                } else {
                    format!(
                        "no suspect from its stage reports ({} answered in the wrong shape)",
                        refused.join(", ")
                    )
                };
                fix_skipped.push(json!({"cluster": cluster.id, "why": why}));
                continue;
            }
            work.push((cluster, suspects));
        }
    }

    let mut clusters_out: Vec<Value> = Vec::new();
    if let Some(shape) = fix_shape {
        for batch in work.chunks(plan.max) {
            let answers = ctx
                .all(batch.iter().map(|entry| {
                    let (cluster, suspects) = entry;
                    let mut asked = Session::new(fix_brief(*cluster, suspects, &plan, &run_id))
                        .answer(shape.clone())
                        .deadline_s(FIX_S)
                        .dir(plan.dir.clone());
                    if let Some(model) = plan.model.as_deref() {
                        asked = asked.model(model);
                    }
                    ctx.session(format!("fix {}", cluster.id), asked)
                }))
                .await;

            for ((cluster, suspects), answer) in batch.iter().zip(answers) {
                let answered = match answer {
                    Ok(answered) => answered,
                    Err(why) => {
                        fix_skipped.push(json!({"cluster": cluster.id, "why": why.to_string()}));
                        continue;
                    }
                };
                let session = answered.session().to_string();
                match answered.json::<FixReport>() {
                    Ok(report) => clusters_out.push(json!({
                        "cluster": cluster.id,
                        "stages": cluster.stages,
                        "files": cluster.files,
                        "suspects": suspects.len(),
                        "session": session,
                        "branch": report.branch,
                        "items": report
                            .items
                            .iter()
                            .map(|item| json!({
                                "suspect": item.suspect,
                                "stage": item.stage,
                                "status": item.status,
                            }))
                            .collect::<Vec<_>>(),
                    })),
                    Err(why) => {
                        fix_skipped.push(json!({"cluster": cluster.id, "why": why.to_string()}));
                    }
                }
            }
        }
    }

    // A stage whose suspects no cluster claims is a person's to place: named with what it reported.
    let claimed: Vec<&str> = clusters
        .iter()
        .flat_map(|cluster| cluster.stages.iter().map(String::as_str))
        .collect();
    let unclustered: Vec<Value> = reports
        .iter()
        .filter(|(id, _)| !claimed.contains(&id.as_str()))
        .map(|(id, suspects)| json!({"stage": id, "suspects": suspects.len()}))
        .collect();

    // `publish.sh` last and once: it rebuilds the page and publishes it only when what it reads
    // changed, so a run that asked nothing new still leaves the page up to date.
    let published = if plan.publish {
        let mut argv = vec![format!("{}/publish.sh", plan.dir), plan.dir.clone()];
        if !doc.publish.id.is_empty() {
            argv.push(doc.publish.id.clone());
        }
        let ran = ctx
            .run(
                "publish",
                Command::new(std::iter::once("bash".to_string()).chain(argv))
                    .dir(plan.dir.clone())
                    .deadline_s(PUBLISH_S)
                    .idempotent(),
            )
            .await?;
        let out = ran.text()?;
        Some(out.lines().next().unwrap_or("").trim().to_string())
    } else {
        None
    };

    Ok(json!({
        "audit": plan.dir,
        "artifact": doc.publish.id,
        "asked": asked_count,
        "of": total,
        "at_once": plan.max,
        "model": plan.model,
        "stages": stages_out,
        "skipped": stage_skipped,
        "clusters": clusters_out,
        "fix_skipped": fix_skipped,
        "fix_note": fix_note,
        "unclustered": unclustered,
        "publish": published,
    }))
}

/// Where the audit folder is and how far this run goes.
struct Plan {
    dir: String,
    max: usize,
    model: Option<String>,
    /// The stages `--stage` names; every audited stage when it names none.
    only: Option<Vec<String>>,
    fix: bool,
    publish: bool,
}

/// The arguments, or why the run cannot start. Every word is checked before a file is read or a
/// session asked for, so a typo costs no session.
fn plan(args: &[String]) -> Result<Plan, Error> {
    const WORDS: &str = "--audit, --stage, --max, --model, --no-fix and --no-publish";
    let wrong = |why: String| Error::failed(why);
    let mut dir: Option<String> = None;
    let mut max = DEFAULT_MAX;
    let mut model = Some(DEFAULT_MODEL.to_string());
    let mut only: Vec<String> = Vec::new();
    let mut stage_given = false;
    let mut fix = true;
    let mut publish = true;
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].trim();
        match flag {
            "--no-fix" => {
                fix = false;
                i += 1;
                continue;
            }
            "--no-publish" => {
                publish = false;
                i += 1;
                continue;
            }
            "--audit" | "--stage" | "--max" | "--model" => {}
            other => {
                return Err(wrong(format!(
                    "`{other}` is not a word of this workflow: it takes {WORDS}"
                )));
            }
        }
        let text = args
            .get(i + 1)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && !v.starts_with("--"))
            .ok_or_else(|| wrong(format!("`{flag}` has no value")))?;
        i += 2;
        match flag {
            "--audit" => dir = Some(text.trim_end_matches('/').to_string()),
            "--model" => model = Some(text),
            "--max" => {
                max = text
                    .parse::<usize>()
                    .map_err(|_| wrong(format!("`{text}` is not a number of sessions at once")))?;
            }
            "--stage" => {
                stage_given = true;
                for id in text.split(',') {
                    let id = id.trim();
                    if !id.is_empty() {
                        only.push(id.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    if max == 0 {
        return Err(wrong("--max is 0: no session would run".into()));
    }
    if stage_given && only.is_empty() {
        return Err(wrong("--stage names no stage".into()));
    }
    let dir = dir.ok_or_else(|| {
        wrong("no --audit: name the audit folder, e.g. --audit ~/…/designs/pipeline-memory".into())
    })?;
    if dir.is_empty() {
        return Err(wrong("--audit is `/`, which is no audit folder".into()));
    }
    Ok(Plan {
        dir,
        max,
        model,
        only: if only.is_empty() { None } else { Some(only) },
        fix,
        publish,
    })
}

/// A file of the audit folder, printed: the workflow has no files of its own, and a `cat` writes
/// nothing, so a resumed run repeats it as freely as it is journaled.
fn read(plan: &Plan, file: &str) -> Command {
    Command::new(["cat", file])
        .dir(plan.dir.clone())
        .deadline_s(READ_S)
        .idempotent()
}

/// The text of the next read, by the name it was asked under: the reads come back in the order
/// they were asked for.
fn next_text<I>(reads: &mut I, file: &str) -> Result<String, Error>
where
    I: Iterator<Item = Result<Ran, Error>>,
{
    match reads.next() {
        Some(read) => read?.text(),
        None => Err(Error::Own(format!("`{file}` was never read"))),
    }
}

fn parse<T: DeserializeOwned>(text: &str, file: &str) -> Result<T, Error> {
    serde_json::from_str(text.trim())
        .map_err(|e| Error::Own(format!("{file} is not the JSON I read it as: {e}")))
}

/// `stages.json`, as far as this workflow reads it. The rest — the slider steps, the intro text,
/// the page's own headings — is `build.py`'s and goes back untouched.
#[derive(Debug, Deserialize)]
struct Stages {
    /// The folder's own brief a stage agent is given, with `{id}`, `{repo}`, `{sha}` and `{scope}`
    /// in it. One place, so every stage is told by the same rules.
    #[serde(default)]
    brief_template: String,
    #[serde(default)]
    publish: Publish,
    #[serde(default)]
    stages: Vec<Stage>,
}

/// What the page is published as.
#[derive(Debug, Default, Deserialize)]
struct Publish {
    #[serde(default)]
    id: String,
}

#[derive(Debug, Deserialize)]
struct Stage {
    id: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    title: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    repo: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    sha: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    scope: String,
    /// A context node (a client, a store) is in the diagram and is nobody's stage: it is the one
    /// that says `"audited": false`. Every other stage leaves the key out, and a key left out is
    /// `true` here, not `bool::default()`.
    #[serde(
        default = "audited_by_default",
        deserialize_with = "audited_unless_false"
    )]
    audited: bool,
}

/// `clusters.json`: the code areas a fix agent works in, and which stages' suspects it is handed.
#[derive(Debug, Deserialize)]
struct Clusters {
    #[serde(default, deserialize_with = "null_is_empty")]
    clusters: Vec<Cluster>,
}

#[derive(Debug, Deserialize)]
struct Cluster {
    id: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    stages: Vec<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    files: Vec<String>,
    #[serde(default, deserialize_with = "null_is_empty")]
    owner: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    ports: String,
}

/// The part of a stage report this workflow reads: its suspects, gathered into the clusters. The
/// blocks and the prose are the page's, and the page reads the file the session wrote.
#[derive(Debug, Deserialize)]
struct Report {
    #[serde(default, deserialize_with = "null_is_empty")]
    stage: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    suspects: Vec<Suspect>,
}

#[derive(Debug, Deserialize)]
struct Suspect {
    title: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    site: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    mechanism: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    evidence: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    trigger: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    estimate: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    severity: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    how_to_prove: String,
}

/// What a fix session answered: the branch it is on and what became of each suspect.
#[derive(Debug, Deserialize)]
struct FixReport {
    #[serde(default, deserialize_with = "null_is_empty")]
    branch: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    items: Vec<FixItem>,
}

#[derive(Debug, Deserialize)]
struct FixItem {
    suspect: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    stage: String,
    #[serde(default, deserialize_with = "null_is_empty")]
    status: String,
}

/// A field the folder may print as `null`, read as its empty value rather than failing the whole
/// file: one node with no scope would otherwise stop a run before it asked anything.
fn null_is_empty<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A stage that leaves `audited` out is one the audit wants read: the key is there to exclude a
/// context node, never to exclude a stage in silence.
fn audited_by_default() -> bool {
    true
}

/// A stage the file does not mark `audited: false` is one the audit wants read.
fn audited_unless_false<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(true))
}

/// The keywords this host's answer checker walks. Anything else refuses the schema, except `$ref`
/// and the `$defs` a `$ref` points into.
const CHECKED: &[&str] = &[
    "type",
    "required",
    "properties",
    "items",
    "enum",
    "additionalProperties",
    "description",
];

/// What names a field or says where the schema came from: documentation the audit folder keeps in
/// its file, which the host has nothing to enforce.
const DOCUMENTATION: &[&str] = &[
    "$schema",
    "title",
    "examples",
    "default",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
];

/// How deep a schema may nest before this walk reads it as a cycle the host would loop on.
const DEPTH_MAX: u32 = 24;

/// The folder's schema, as a shape this host checks. The file is the contract and stays the only
/// copy of it: this drops the documentation keys the host refuses, then walks every node a check
/// reaches, so a keyword the host does not enforce stops the run before a session is spent rather
/// than after every answer it could not have accepted.
fn answer_shape(text: &str, file: &str) -> Result<Value, Error> {
    let value: Value = serde_json::from_str(text.trim())
        .map_err(|e| Error::Own(format!("{file} is not the JSON I read it as: {e}")))?;
    let doc = value
        .as_object()
        .ok_or_else(|| Error::Own(format!("{file} is {}, not an object", kind(&value))))?;
    let mut kept = Map::new();
    for (key, field) in doc {
        let name = key.as_str();
        if DOCUMENTATION.contains(&name) {
            continue;
        }
        if name == "$defs" || name == "$ref" || CHECKED.contains(&name) {
            kept.insert(key.clone(), field.clone());
            continue;
        }
        return Err(Error::Own(format!(
            "`{name}` in {file} is neither a keyword this host checks ({}) nor documentation",
            CHECKED.join(", ")
        )));
    }
    let shape = Value::Object(kept);
    walk(&shape, &shape, file, "the answer", 0)?;
    Ok(shape)
}

/// Every node a check would reach, and any keyword in it the host does not enforce. A definition
/// nothing points at is not walked: the host only checks what its `$ref` chain reaches.
fn walk(schema: &Value, root: &Value, file: &str, what: &str, depth: u32) -> Result<(), Error> {
    if depth > DEPTH_MAX {
        return Err(Error::Own(format!(
            "{file}: the schema nests past {DEPTH_MAX} levels at {what}, which reads as a cycle"
        )));
    }
    let here = follow(root, schema, file)?;
    let Some(map) = here.as_object() else {
        return Err(Error::Own(format!(
            "{file}: the schema at {what} is {}, not an object",
            kind(here)
        )));
    };
    for key in map.keys() {
        if !CHECKED.contains(&key.as_str()) {
            return Err(Error::Own(format!(
                "`{key}` in {file} at {what} is not a keyword this host checks: it checks {}",
                CHECKED.join(", ")
            )));
        }
    }
    if let Some(props) = map.get("properties").and_then(Value::as_object) {
        for (name, sub) in props {
            walk(sub, root, file, &format!("{what}.{name}"), depth + 1)?;
        }
    }
    if let Some(items) = map.get("items") {
        walk(items, root, file, &format!("{what}[0]"), depth + 1)?;
    }
    if let Some(extra) = map.get("additionalProperties").filter(|v| v.is_object()) {
        walk(extra, root, file, &format!("{what}.<the rest>"), depth + 1)?;
    }
    Ok(())
}

/// `$ref` chains, as far as a check would follow them. Only a pointer into this same document
/// resolves: the host does not fetch anything inside a check.
fn follow<'a>(root: &'a Value, schema: &'a Value, file: &str) -> Result<&'a Value, Error> {
    let mut here = schema;
    for _ in 0..8 {
        let Some(ptr) = here.get("$ref") else {
            return Ok(here);
        };
        let ptr = ptr.as_str().ok_or_else(|| {
            Error::Own(format!("{file}: a `$ref` is a string, not {}", kind(ptr)))
        })?;
        here = pointer(root, ptr)
            .ok_or_else(|| Error::Own(format!("{file}: `$ref` `{ptr}` names nothing in it")))?;
    }
    Err(Error::Own(format!(
        "{file}: a `$ref` chain goes past the eight hops a check takes"
    )))
}

/// A JSON Pointer into this same document: `#`, `#/$defs/review`, `#/properties/verdict`.
fn pointer<'a>(root: &'a Value, ptr: &str) -> Option<&'a Value> {
    let rest = ptr.strip_prefix('#')?;
    let mut node = root;
    for seg in rest.split('/').skip(1) {
        let seg = seg.replace("~1", "/").replace("~0", "~");
        node = match node {
            Value::Object(map) => map.get(&seg)?,
            Value::Array(list) => list.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(node)
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a true or false",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// What a stage session is told: the folder's own brief template filled in, and the one thing the
/// template cannot know — that the workflow needs the report as the final message.
fn stage_brief(stage: &Stage, doc: &Stages, run_id: &str) -> String {
    let filled = doc
        .brief_template
        .replace("{id}", &stage.id)
        .replace("{title}", &stage.title)
        .replace("{scope}", &stage.scope)
        .replace("{repo}", &stage.repo)
        .replace("{sha}", &stage.sha);
    format!(
        "{filled}\n\n\
         Run: {run_id}. The folder you are in is the audit folder, where `{id}/` and the spec are.\n\n\
         The workflow that started you is waiting on one thing: your entire final message is the \
         JSON of `{id}/stage.json` and nothing else — no prose, no code fence, no closing summary. \
         Write `{id}/stage.json` and `{id}/notes.md` first, so the page has them even if this turn \
         is lost. The host checks the final message against `stage.schema.json` before the \
         workflow sees it; an answer in any other shape is named in the run's result and is not \
         asked again in this run.",
        id = stage.id,
    )
}

/// What a fix session is told: its cluster, the files that are its own, and the suspects the stage
/// reports handed it, whole — a fix agent confirms each one against the code before editing.
fn fix_brief(
    cluster: &Cluster,
    suspects: &[(&str, &Suspect)],
    plan: &Plan,
    run_id: &str,
) -> String {
    let mut handed = String::new();
    for (stage, suspect) in suspects {
        handed.push_str(&format!(
            "- [{stage}] {title} — {site} ({severity})\n  mechanism: {mechanism}\n  evidence: \
             {evidence}\n  trigger: {trigger}\n  estimate: {estimate}\n  how to prove: {prove}\n",
            title = suspect.title,
            site = suspect.site,
            severity = suspect.severity,
            mechanism = suspect.mechanism,
            evidence = suspect.evidence,
            trigger = suspect.trigger,
            estimate = suspect.estimate,
            prove = suspect.how_to_prove,
        ));
    }
    let files = if cluster.files.is_empty() {
        "none named — confirm each suspect before editing".to_string()
    } else {
        cluster.files.join(", ")
    };
    let owner = if cluster.owner.is_empty() {
        "unnamed"
    } else {
        cluster.owner.as_str()
    };
    let ports = if cluster.ports.is_empty() {
        "none named"
    } else {
        cluster.ports.as_str()
    };
    format!(
        "You are one fix agent of the audit in {dir}. Read {dir}/FIX-SPEC.md first and follow it \
         exactly, and read the stage report of each stage named below before you touch anything.\n\n\
         cluster: {id}\ncode area (this cluster's files, and no other cluster's): {files}\nowner \
         seat: {owner}\nports: {ports}\nrun: {run_id}\n\n\
         Suspects handed to you from the stage reports. Confirm each one against the code before \
         changing it: one that is not real is an answer, not a failure.\n\n{handed}\n\
         Write your result to `{id}/fix.json` and your prose to `{id}/notes.md`. Your entire final \
         message is the JSON of `{id}/fix.json` and nothing else — no prose, no code fence. The \
         host checks it against `fix.schema.json` in {dir} before the workflow sees it. In every \
         item, `suspect` is a title from the stage reports above and `stage` is the stage that \
         reported it.",
        dir = plan.dir,
        id = cluster.id,
    )
}
