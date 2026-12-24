//! The one-call authoring path: a work item and a few words become a stored spec, with tiles that
//! default from the source's kind. The MCP tool `dashboard_start` and `letibot-dash start` both
//! come here, so an agent and a person get the same page.

use serde_json::{Value, json};

/// What an agent names. `work` is one of `{"seat_job": "j12"}`, `{"job": "j3", "session": "s-.."}`,
/// `{"row": "content", "seat": ".."}` (or `"session"`), `{"session": "s-.."}`,
/// `{"monitor": "name", "session": "s-.."}`. The rest is optional.
pub struct Ask<'a> {
    pub work: &'a Value,
    /// The seat a `seat_job` or a seat `row` belongs to, when `work` does not say.
    pub seat: Option<&'a str>,
    pub title: Option<&'a str>,
    pub id: Option<&'a str>,
    /// A named parser or `{"regex": ...}` for a job's log.
    pub parse: Option<&'a Value>,
    pub expect_s: Option<f64>,
    /// Tiles to use instead of the defaults; they bind to the source named `work`.
    pub tiles: Option<&'a Value>,
    /// More named sources, beside `work`.
    pub sources: Option<&'a Value>,
    pub project: Option<&'a str>,
    pub ttl_s: Option<u64>,
    pub lede: Option<&'a str>,
}

/// The source `work` names, its words for the title, and a default id.
fn work_source(a: &Ask<'_>) -> Result<(Value, String, String), String> {
    let w = a.work;
    let s = |k: &str| w[k].as_str();
    let seat = s("seat").or(a.seat);
    if let Some(handle) = s("seat_job") {
        let seat = seat.ok_or("a seat_job dashboard needs the seat the job belongs to")?;
        return Ok((
            json!({"kind": "seat_job", "seat": seat, "handle": handle}),
            format!("job {handle}"),
            format!("job-{handle}"),
        ));
    }
    if let Some(handle) = s("job") {
        let session = s("session").ok_or("a job dashboard names its session")?;
        return Ok((
            json!({"kind": "job", "session": session, "handle": handle}),
            format!("job {handle}"),
            format!("job-{}-{handle}", short(session)),
        ));
    }
    if let Some(content) = s("row") {
        let mut src = json!({"kind": "row", "content": content});
        match (s("session"), seat) {
            (Some(session), _) => src["session"] = json!(session),
            (None, Some(seat)) => src["seat"] = json!(seat),
            (None, None) => {
                return Err(
                    "a row dashboard names the seat or session whose board it is on".into(),
                );
            }
        }
        let title: String = content
            .split(" — ")
            .next()
            .unwrap_or(content)
            .chars()
            .take(60)
            .collect();
        return Ok((src, title, format!("row-{}", slug(content))));
    }
    if let Some(name) = s("monitor") {
        let session = s("session").ok_or("a monitor dashboard names its session")?;
        return Ok((
            json!({"kind": "monitor", "session": session, "name": name}),
            format!("monitor {name}"),
            format!("monitor-{}-{}", short(session), slug(name)),
        ));
    }
    if let Some(session) = s("session") {
        return Ok((
            json!({"kind": "session", "session": session}),
            format!("session {session}"),
            format!("session-{}", short(session)),
        ));
    }
    Err("`work` names a seat_job, job, row, monitor or session".into())
}

fn short(id: &str) -> String {
    slug(
        &id.chars()
            .rev()
            .take(12)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>(),
    )
}

/// An artifact-safe slug of some words.
pub fn slug(words: &str) -> String {
    let mut out = String::new();
    for c in words.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// The tiles a source kind gets when the agent names none.
fn default_tiles(kind: &str, parse: Option<&Value>) -> Vec<Value> {
    let mut t = Vec::new();
    match kind {
        "seat_job" | "job" => {
            t.push(
                json!({"type": "status", "id": "job", "title": "Job", "wide": true,
                "bind": {"pill": "work.state", "blurb": "work.name", "note": "work.last_line"}}),
            );
            match parse.and_then(Value::as_str) {
                Some("rsync-progress2") => {
                    t.push(json!({"type": "progress", "id": "copy", "label": "Copied", "max": 100, "wide": true,
                        "bind": {"value": "work.percent", "rate": "work.rate", "eta_s": "work.eta_s"}}));
                    t.push(
                        json!({"type": "number", "id": "bytes", "label": "Bytes moved", "unit": "B",
                        "bind": "work.bytes"}),
                    );
                    t.push(
                        json!({"type": "series", "id": "trend", "label": "Bytes over time",
                        "bind": {"points": "work.bytes"}}),
                    );
                }
                Some("counter") => {
                    t.push(json!({"type": "progress", "id": "done", "label": "Done", "max": 100, "wide": true,
                        "bind": {"value": "work.percent"}}));
                    t.push(json!({"type": "number", "id": "count", "label": "Items done", "bind": "work.done"}));
                    t.push(
                        json!({"type": "series", "id": "trend", "label": "Items over time",
                        "bind": {"points": "work.done"}}),
                    );
                }
                _ => {}
            }
            t.push(
                json!({"type": "number", "id": "elapsed", "label": "Running for", "unit": "s",
                "bind": "work.elapsed_s"}),
            );
            t.push(
                json!({"type": "number", "id": "output", "label": "Output", "unit": "B",
                "bind": "work.produced"}),
            );
            t.push(
                json!({"type": "log", "id": "tail", "label": "Last lines", "wide": true,
                "bind": {"lines": "work.lines"}}),
            );
        }
        "session" => {
            t.push(
                json!({"type": "status", "id": "session", "title": "Session", "wide": true,
                "bind": {"pill": "work.state", "blurb": "work.title", "note": "work.model"}}),
            );
            t.push(json!({"type": "number", "id": "items", "label": "Transcript rows", "bind": "work.items"}));
            t.push(
                json!({"type": "number", "id": "context", "label": "Context", "unit": "tokens",
                "bind": "work.context_tokens"}),
            );
            t.push(json!({"type": "number", "id": "idle", "label": "Idle for", "unit": "s", "bind": "work.idle_s"}));
        }
        "row" => {
            t.push(
                json!({"type": "status", "id": "row", "title": "Board row", "wide": true,
                "bind": {"pill": "work.status", "blurb": "work.content"}}),
            );
            t.push(
                json!({"type": "number", "id": "done", "label": "Rows done", "bind": "work.done"}),
            );
            t.push(json!({"type": "number", "id": "total", "label": "Rows on the board", "bind": "work.total"}));
        }
        "monitor" => {
            t.push(
                json!({"type": "status", "id": "monitor", "title": "Monitor", "wide": true,
                "bind": {"pill": "work.state", "blurb": "work.name"}}),
            );
            t.push(json!({"type": "number", "id": "age", "label": "Declared for", "unit": "s", "bind": "work.age_s"}));
        }
        _ => {}
    }
    t
}

/// The spec for a work item, validated but not stored.
pub fn spec(a: &Ask<'_>) -> Result<Value, String> {
    let (mut src, words, default_id) = work_source(a)?;
    let kind = src["kind"].as_str().unwrap_or_default().to_string();
    if let Some(p) = a.parse {
        src["parse"] = p.clone();
    }
    let log_kind = matches!(kind.as_str(), "seat_job" | "job");
    match a.expect_s {
        Some(e) => src["expect_s"] = json!(e),
        None if log_kind && a.parse.is_some() => src["expect_s"] = json!(30),
        None => {}
    }
    let mut sources = serde_json::Map::new();
    sources.insert("work".into(), src);
    if let Some(more) = a.sources.and_then(Value::as_object) {
        for (k, v) in more {
            if k == "work" {
                return Err("`sources` may not redefine `work`".into());
            }
            sources.insert(k.clone(), v.clone());
        }
    }
    let tiles = match a.tiles {
        Some(Value::Array(t)) if !t.is_empty() => t.clone(),
        Some(_) => return Err("`tiles` is a non-empty list of dashboard tiles".into()),
        None => default_tiles(&kind, a.parse),
    };
    let title = a.title.map(str::to_string).unwrap_or(words);
    let id = a.id.map(str::to_string).unwrap_or(default_id);
    let mut doc = json!({"type": "dashboard", "id": "dash", "eyebrow": "live", "title": title, "tiles": tiles});
    if let Some(l) = a.lede {
        doc["lede"] = json!(l);
    }
    let mut spec = json!({
        "id": id,
        "title": title,
        "owner": "work",
        "sources": sources,
        "heartbeat_s": crate::DEFAULT_HEARTBEAT_S,
        "min_publish_s": crate::DEFAULT_MIN_PUBLISH_S,
        "ttl_s": a.ttl_s.unwrap_or(crate::DEFAULT_TTL_S),
        "doc": doc,
    });
    if let Some(p) = a.project {
        spec["project"] = json!(p);
    }
    if let Some(seat) = a.seat {
        spec["notify"] = json!(seat);
    }
    let issues = letibot_wire::ui::validate_spec(&spec);
    if !issues.is_empty() {
        let words: Vec<String> = issues.iter().map(ToString::to_string).collect();
        return Err(format!(
            "the dashboard would not be valid: {}",
            words.join("; ")
        ));
    }
    Ok(spec)
}

/// Build and store: what the tool answers.
pub fn start(dir: &std::path::Path, a: &Ask<'_>) -> Result<Value, String> {
    let spec = spec(a)?;
    let at = crate::store(dir, &spec)?;
    let id = spec["id"].as_str().unwrap_or_default();
    Ok(json!({
        "dashboard": id,
        "spec": at.join("spec.json"),
        "said": format!(
            "dashboard `{id}` stored; the box's supervisor publishes it as artifact `{id}`, \
             refreshes it while the work runs, and freezes it when the work ends. Nothing to feed."
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask<'a>(work: &'a Value, parse: Option<&'a Value>) -> Ask<'a> {
        Ask {
            work,
            seat: Some("cc@letibot"),
            title: None,
            id: None,
            parse,
            expect_s: None,
            tiles: None,
            sources: None,
            project: None,
            ttl_s: None,
            lede: None,
        }
    }

    #[test]
    fn every_work_kind_gets_a_valid_spec_with_default_tiles() {
        let parse = json!("rsync-progress2");
        for (work, parse) in [
            (json!({"seat_job": "j12"}), Some(&parse)),
            (json!({"seat_job": "j12"}), None),
            (json!({"job": "j3", "session": "s-123456789012345"}), None),
            (json!({"row": "Copy the models — to lab1x1"}), None),
            (json!({"session": "s-1"}), None),
            (json!({"monitor": "ci", "session": "s-1"}), None),
        ] {
            let s = spec(&ask(&work, parse)).unwrap_or_else(|e| panic!("{work}: {e}"));
            assert_eq!(s["owner"], "work");
            assert!(!s["doc"]["tiles"].as_array().unwrap().is_empty(), "{work}");
        }
        let s = spec(&ask(&json!({"seat_job": "j12"}), Some(&parse))).unwrap();
        assert_eq!(s["id"], "job-j12");
        assert_eq!(s["sources"]["work"]["expect_s"], 30);
        assert_eq!(s["doc"]["tiles"][1]["type"], "progress");
    }

    #[test]
    fn a_bad_ask_is_refused_in_words() {
        let mut a = ask(&Value::Null, None);
        assert!(spec(&a).unwrap_err().contains("`work`"));
        let work = json!({"seat_job": "j1"});
        a.work = &work;
        let tiles = json!([{"type": "number", "id": "x", "label": "x", "bind": "log.x"}]);
        a.tiles = Some(&tiles);
        assert!(spec(&a).unwrap_err().contains("no source log"));
    }

    #[test]
    fn slugs_are_artifact_ids() {
        assert_eq!(
            slug("Copy the models — to lab1x1!"),
            "copy-the-models-to-lab1x1"
        );
        assert!(letibot_wire::ui::artifact_id_ok(&format!(
            "row-{}",
            slug(&"x".repeat(100))
        )));
    }
}
