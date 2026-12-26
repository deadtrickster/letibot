//! Live dashboards that do not rot (component-language.md section 10).
//!
//! A dashboard is a spec on disk: a dashboard document whose tiles `bind` to named sources. The
//! supervisor reads the sources, fills the tiles, publishes the page through artifactd under one id
//! per work item, turns silent sources stale, freezes the page when its owner's work ends, and
//! collects it after a TTL. Nothing here depends on the agent that asked: the spec and the state
//! beside it are the whole memory, so a restart resumes where the last pass stopped.

pub mod build;
pub mod cli;
pub mod parse;
pub mod sources;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::sources::{Ctx, Reading};

/// Numbers kept per bound field, for `points`.
const HISTORY: usize = 120;
/// A source silent for this many of its intervals, with no owner, orphans the page.
const ORPHAN_INTERVALS: u64 = 10;
pub const DEFAULT_TTL_S: u64 = 7 * 86_400;
pub const DEFAULT_HEARTBEAT_S: u64 = 300;
pub const DEFAULT_MIN_PUBLISH_S: u64 = 30;
/// Versions an artifact keeps once published by this supervisor (artifactd prunes the rest).
pub const DEFAULT_KEEP_VERSIONS: u64 = 5;
pub const TAG: &str = "live-dashboard";

/// What a pass needs from the box.
#[derive(Clone)]
pub struct Env {
    /// Where specs live, one directory per dashboard.
    pub dir: PathBuf,
    /// The daemon's store, for the store-backed sources.
    pub store: PathBuf,
    /// The artifactd CLI; `None` writes the page and publishes nothing (tests).
    pub artifactd: Option<PathBuf>,
    /// `PATH` for what a pass spawns: this box's `path` from `hosts.toml` in front of the daemon's.
    /// `None` inherits.
    pub path: Option<std::ffi::OsString>,
    /// The renderer's classic build, copied beside each page.
    pub components_js: PathBuf,
    /// Told once per transition: a source went silent, the page was orphaned.
    pub attention: Option<Attention>,
}

/// The owner to tell (a seat handle, when the spec names one) and the words.
pub type Attention = Arc<dyn Fn(Option<&str>, &str) + Send + Sync>;

impl Env {
    /// The box's defaults: `$LETIBOT_DASH_DIR` or `<data>/dashboards`, `$LETIBOT_STORE` or the data
    /// directory, `$LETIBOT_COMPONENTS_JS` or `<data>/components/components.js`.
    pub fn from_env() -> Result<Env, String> {
        let data = data_dir()?;
        let var = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Ok(Env {
            dir: var("LETIBOT_DASH_DIR").unwrap_or_else(|| data.join("dashboards")),
            store: var("LETIBOT_STORE").unwrap_or_else(|| data.clone()),
            artifactd: Some(var("LETIBOT_ARTIFACTD").unwrap_or_else(|| "artifactd".into())),
            path: letibot_tools::remote::Hosts::load().local_path(&letibot_room::host_name()),
            components_js: var("LETIBOT_COMPONENTS_JS")
                .unwrap_or_else(|| data.join("components").join("components.js")),
            attention: None,
        })
    }
}

/// `$XDG_DATA_HOME/letibot`, else `~/.local/share/letibot`.
pub fn data_dir() -> Result<PathBuf, String> {
    if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(x).join("letibot"));
    }
    let home = std::env::var_os("HOME").ok_or("no $HOME: the dashboards have no default")?;
    Ok(PathBuf::from(home).join(".local/share/letibot"))
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Epoch ms as RFC 3339 UTC, the `at` every tile carries.
pub fn iso(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        ms % 1000
    )
}

/// What the supervisor remembers about one dashboard between passes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// `live`, `final` or `orphan`.
    pub status: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub readings: BTreeMap<String, Stored>,
    /// `source.field` to `[at_ms, value]`, numbers only.
    #[serde(default)]
    pub history: BTreeMap<String, Vec<(u64, f64)>>,
    #[serde(default)]
    pub published_hash: String,
    #[serde(default)]
    pub published_at: u64,
    /// The snapshot after the freeze reached artifactd.
    #[serde(default)]
    pub final_published: bool,
    /// The stale set (or frozen status) attention was last raised for.
    #[serde(default)]
    pub attention: String,
    #[serde(default)]
    pub refreshed_at: u64,
    #[serde(default)]
    pub frozen_at: u64,
    #[serde(default)]
    pub versions: u64,
    /// The last publish failure, logged once until it changes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publish_error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Stored {
    pub at_ms: Option<u64>,
    #[serde(default)]
    pub fields: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

impl State {
    fn fresh() -> State {
        State {
            status: "live".into(),
            ..State::default()
        }
    }

    fn frozen(&self) -> bool {
        self.status != "live"
    }
}

/// What one pass did with a dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Live,
    Final,
    Orphan,
    Collected,
}

fn spec_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(id).join("spec.json")
}

/// Every dashboard id under `dir`.
pub fn list(dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("spec.json").is_file())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    ids.sort();
    ids
}

pub fn load_state(dir: &Path, id: &str) -> State {
    let Ok(text) = std::fs::read_to_string(dir.join(id).join("state.json")) else {
        return State::fresh();
    };
    if let Ok(s) = serde_json::from_str(&text) {
        return s;
    }
    // A state another writer shaped differently keeps its lifecycle and loses only the readings,
    // so a frozen page is never brought back to life by a format change.
    let mut v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.remove("history");
        o.remove("readings");
    }
    serde_json::from_value(v).unwrap_or_else(|_| State::fresh())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Store a validated spec. One dashboard per work item: a second store under the same id replaces
/// the spec and starts its state over, and the artifact keeps its id.
pub fn store(dir: &Path, spec: &Value) -> Result<PathBuf, String> {
    let issues = letibot_wire::ui::validate_spec(spec);
    if !issues.is_empty() {
        let words: Vec<String> = issues.iter().map(ToString::to_string).collect();
        return Err(format!(
            "the dashboard spec is not valid: {}",
            words.join("; ")
        ));
    }
    for (name, src) in spec["sources"].as_object().into_iter().flatten() {
        if let Some(re) = src["parse"]["regex"].as_str() {
            parse::regex_ok(re).map_err(|e| format!("source {name}: {e}"))?;
        }
    }
    let id = spec["id"].as_str().unwrap_or_default();
    let at = dir.join(id);
    std::fs::create_dir_all(&at).map_err(|e| format!("{}: {e}", at.display()))?;
    let text = serde_json::to_string_pretty(spec).map_err(|e| e.to_string())?;
    write_atomic(&at.join("spec.json"), text.as_bytes())
        .map_err(|e| format!("{}: {e}", at.display()))?;
    let _ = std::fs::remove_file(at.join("state.json"));
    Ok(at)
}

fn log(env: &Env, id: &str, msg: &str) {
    let line = format!("{} {id} {msg}\n", iso(now_ms()));
    eprint!("dash: {line}");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(env.dir.join("dash.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}

fn num(v: &Value, key: &str, default: u64) -> u64 {
    v[key].as_f64().map_or(default, |x| x.max(0.0) as u64)
}

/// The document as it stands: every bound prop filled from the readings, each bound tile stamped
/// with its source's own time and interval, and the page's `live` block.
pub fn materialize(spec: &Value, state: &State) -> Value {
    let mut doc = spec["doc"].clone();
    fill(&mut doc, spec, state);
    let owner = spec["owner"].as_str().map(|o| {
        let src = &spec["sources"][o];
        let what = ["handle", "content", "session", "name", "pid", "path", "url"]
            .iter()
            .find_map(|k| match &src[*k] {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .unwrap_or_default();
        format!("{} {what}", src["kind"].as_str().unwrap_or(o))
            .trim()
            .to_string()
    });
    let mut live = Map::new();
    live.insert("state".into(), json!(state.status));
    live.insert("at".into(), json!(iso(state.refreshed_at)));
    live.insert(
        "expect_s".into(),
        json!(num(spec, "heartbeat_s", DEFAULT_HEARTBEAT_S)),
    );
    if !state.reason.is_empty() {
        live.insert("reason".into(), json!(state.reason));
    }
    if let Some(o) = owner {
        live.insert("owner".into(), json!(o));
    }
    if let Some(o) = doc.as_object_mut() {
        o.insert("live".into(), Value::Object(live));
        let mut out = Map::new();
        out.insert("ui".into(), json!(letibot_wire::ui::UI_VERSION));
        out.extend(std::mem::take(o));
        return Value::Object(out);
    }
    doc
}

fn fill(node: &mut Value, spec: &Value, state: &State) {
    let binds: Vec<(String, String)> = match node.get("bind") {
        Some(Value::String(r)) => vec![("value".into(), r.clone())],
        Some(Value::Object(m)) => m
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect(),
        _ => Vec::new(),
    };
    if let Some(o) = node.as_object_mut() {
        o.remove("bind");
        let mut stamp: Option<(u64, String)> = None;
        for (prop, reference) in binds {
            let Some((src, field)) = reference.split_once('.') else {
                continue;
            };
            let reading = state.readings.get(src);
            let v = reading.and_then(|r| r.fields.get(field));
            match prop.as_str() {
                "points" | "trend" => {
                    let pts: Vec<f64> = state
                        .history
                        .get(&reference)
                        .map(|h| h.iter().map(|p| p.1).collect())
                        .unwrap_or_default();
                    o.insert(prop.clone(), json!(pts));
                }
                "lines" => {
                    let lines: Vec<Value> = v
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .map(|l| json!({"text": l.as_str().map_or_else(|| l.to_string(), str::to_string)}))
                                .collect()
                        })
                        .unwrap_or_default();
                    o.insert(prop.clone(), json!(lines));
                }
                _ => {
                    if let Some(v) = v.filter(|v| !v.is_null()) {
                        o.insert(prop.clone(), v.clone());
                    }
                }
            }
            if let Some(at) = reading.and_then(|r| r.at_ms)
                && stamp.as_ref().is_none_or(|(t, _)| at < *t)
            {
                stamp = Some((at, src.to_string()));
            }
        }
        if let Some((at, src)) = stamp {
            o.insert("at".into(), json!(iso(at)));
            o.insert("source".into(), json!(src));
            if let Some(e) = spec["sources"][&src]["expect_s"].as_f64() {
                o.insert("expect_s".into(), json!(e));
            }
        }
    }
    for key in ["tiles", "children", "actions"] {
        if let Some(kids) = node.get_mut(key).and_then(Value::as_array_mut) {
            for k in kids {
                fill(k, spec, state);
            }
        }
    }
}

/// The published page: the document inline, rendered by the vendored renderer; a page whose
/// renderer is missing still shows the document as text.
pub fn page(doc: &Value, title: &str) -> String {
    let json = doc.to_string().replace('<', "\\u003c");
    let title: String = title
        .chars()
        .filter(|c| !matches!(c, '<' | '&' | '"'))
        .collect();
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<title>{title}</title>
<style>html,body{{margin:0;background:#EEF1F4}}@media (prefers-color-scheme:dark){{html,body{{background:#0F141A;color:#DDE3EA}}}}body{{padding:8px}}</style>
</head><body><div id="app"></div>
<script id="doc" type="application/json">{json}</script>
<script src="components.js"></script>
<script>
var doc = JSON.parse(document.getElementById('doc').textContent);
if (window.LetibotComponents) LetibotComponents.render(doc, document.getElementById('app'), {{theme: 'auto'}});
else document.getElementById('app').textContent = JSON.stringify(doc, null, 1);
</script>
</body></html>
"#
    )
}

fn publish(env: &Env, spec: &Value, doc: &Value) -> Result<(), String> {
    let id = spec["id"].as_str().unwrap_or_default();
    let out = env.dir.join(id).join("out");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let title = spec["title"].as_str().unwrap_or(id);
    let mut files = vec!["index.html", "doc.json"];
    std::fs::write(out.join("index.html"), page(doc, title)).map_err(|e| e.to_string())?;
    std::fs::write(
        out.join("doc.json"),
        serde_json::to_string_pretty(doc).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    if std::fs::copy(&env.components_js, out.join("components.js")).is_ok() {
        files.push("components.js");
    }
    let Some(cli) = &env.artifactd else {
        return Ok(());
    };
    let mut cmd = command(env, cli);
    cmd.arg("publish");
    for f in &files {
        cmd.arg(out.join(f));
    }
    cmd.args(["--id", id, "--title", title, "--tag", TAG]);
    if let Some(p) = spec["project"].as_str() {
        cmd.args(["--project", p]);
    }
    let r = cmd
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", cli.display()))?;
    if !r.status.success() {
        let said = String::from_utf8_lossy(if r.stderr.is_empty() {
            &r.stdout
        } else {
            &r.stderr
        });
        return Err(format!("publish failed: {}", said.trim()));
    }
    Ok(())
}

/// `prog` with the box's `PATH`: a bare name resolves where the operator's tools live.
fn command(env: &Env, prog: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(prog);
    if let Some(p) = &env.path {
        cmd.env("PATH", p);
    }
    cmd
}

fn collect(env: &Env, id: &str) {
    if let Some(cli) = &env.artifactd {
        let _ = command(env, cli)
            .args(["delete", id])
            .stdin(std::process::Stdio::null())
            .output();
    }
    let _ = std::fs::remove_dir_all(env.dir.join(id));
}

fn raise(env: &Env, spec: &Value, words: &str) {
    let id = spec["id"].as_str().unwrap_or_default();
    log(env, id, &format!("attention: {words}"));
    if let Some(argv) = spec["attention"].as_array()
        && let Some((prog, rest)) = argv.split_first()
        && let Some(prog) = prog.as_str()
    {
        let args: Vec<&str> = rest.iter().filter_map(Value::as_str).collect();
        let _ = command(env, prog)
            .args(args)
            .arg(words)
            .stdin(std::process::Stdio::null())
            .output();
    }
    if let Some(tell) = &env.attention {
        tell(spec["notify"].as_str(), words);
    }
}

/// One refresh of one dashboard at `now`.
pub fn pass(env: &Env, id: &str, now: u64) -> Result<Outcome, String> {
    let text = std::fs::read_to_string(spec_path(&env.dir, id)).map_err(|e| e.to_string())?;
    let spec: Value = serde_json::from_str(&text).map_err(|e| format!("spec.json: {e}"))?;
    let mut state = load_state(&env.dir, id);
    let ttl_ms = num(&spec, "ttl_s", DEFAULT_TTL_S) * 1000;
    if state.frozen() && state.final_published {
        if now.saturating_sub(state.frozen_at) > ttl_ms {
            log(env, id, "ttl passed, collecting");
            collect(env, id);
            return Ok(Outcome::Collected);
        }
        return Ok(outcome(&state));
    }

    if !state.frozen() {
        let ctx = Ctx {
            store: &env.store,
            now_ms: now,
        };
        let mut ended: BTreeMap<String, String> = BTreeMap::new();
        for (name, src) in spec["sources"].as_object().into_iter().flatten() {
            let r: Reading = sources::read(src, &ctx);
            if let Some(e) = &r.ended {
                ended.insert(name.clone(), e.clone());
            }
            record(&mut state, name, r);
        }
        let owner = spec["owner"].as_str();
        if let Some(why) = owner.and_then(|o| ended.get(o)) {
            state.status = "final".into();
            state.reason = exit_words(&spec).unwrap_or_else(|| why.clone());
        } else if owner.is_none() && all_silent(&spec, &state, now) {
            state.status = "orphan".into();
            state.reason = "no owner, and every source has been silent".into();
        }
    }

    let stale = stale_sources(&spec, &state, now);
    let key = if state.frozen() {
        state.status.clone()
    } else {
        stale.join(",")
    };
    if key != state.attention {
        if !stale.is_empty() && !state.frozen() {
            let words: Vec<String> = stale
                .iter()
                .map(|s| {
                    let at = state.readings.get(s).and_then(|r| r.at_ms).unwrap_or(now);
                    let expect = spec["sources"][s]["expect_s"].as_f64().unwrap_or(0.0);
                    format!(
                        "{s} silent for {} s, expected every {expect} s",
                        now.saturating_sub(at) / 1000
                    )
                })
                .collect();
            raise(
                env,
                &spec,
                &format!("dashboard {id} is stale: {}", words.join("; ")),
            );
        }
        if state.status == "orphan" {
            raise(
                env,
                &spec,
                &format!("dashboard {id} is orphaned and frozen"),
            );
        }
        state.attention = key;
    }

    state.refreshed_at = now;
    let doc = materialize(&spec, &state);
    let mut body = doc.clone();
    body["live"]["at"] = Value::Null;
    let hash = format!("{:016x}", fnv(body.to_string().as_bytes()));
    let heartbeat = num(&spec, "heartbeat_s", DEFAULT_HEARTBEAT_S) * 1000;
    let gap = num(&spec, "min_publish_s", DEFAULT_MIN_PUBLISH_S) * 1000;
    let due = state.frozen()
        || state.published_at == 0
        || (hash != state.published_hash && now.saturating_sub(state.published_at) >= gap)
        || now.saturating_sub(state.published_at) >= heartbeat;
    if due {
        match publish(env, &spec, &doc) {
            Ok(()) => {
                state.published_hash = hash;
                state.published_at = now;
                state.versions += 1;
                if state.frozen() {
                    state.final_published = true;
                    state.frozen_at = now;
                }
                log(env, id, &format!("published ({})", state.status));
                state.publish_error.clear();
            }
            Err(why) => {
                if why != state.publish_error {
                    log(env, id, &why);
                    state.publish_error = why;
                }
            }
        }
    }
    let text = serde_json::to_string(&state).map_err(|e| e.to_string())?;
    write_atomic(&env.dir.join(id).join("state.json"), text.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(outcome(&state))
}

fn outcome(state: &State) -> Outcome {
    match state.status.as_str() {
        "final" => Outcome::Final,
        "orphan" => Outcome::Orphan,
        _ => Outcome::Live,
    }
}

fn record(state: &mut State, name: &str, r: Reading) {
    let Some(at) = r.at_ms.filter(|_| r.why.is_none()) else {
        let kept = state.readings.entry(name.to_string()).or_default();
        kept.why = r.why;
        return;
    };
    for (f, v) in &r.fields {
        let Some(x) = v.as_f64() else { continue };
        let h = state.history.entry(format!("{name}.{f}")).or_default();
        if h.last().is_none_or(|p| p.0 != at) {
            h.push((at, x));
        }
        if h.len() > HISTORY {
            h.drain(..h.len() - HISTORY);
        }
    }
    state.readings.insert(
        name.to_string(),
        Stored {
            at_ms: Some(at),
            fields: r.fields,
            why: None,
        },
    );
}

fn exit_words(spec: &Value) -> Option<String> {
    let code = std::fs::read_to_string(spec["exit_file"].as_str()?).ok()?;
    Some(format!("the job ended with exit {}", code.trim()))
}

fn all_silent(spec: &Value, state: &State, now: u64) -> bool {
    spec["sources"].as_object().is_some_and(|s| {
        s.iter().all(|(n, src)| {
            let expect = src["expect_s"].as_f64().unwrap_or(60.0) as u64;
            state
                .readings
                .get(n)
                .and_then(|r| r.at_ms)
                .is_none_or(|at| now.saturating_sub(at) > expect * ORPHAN_INTERVALS * 1000)
        })
    })
}

/// Sources silent past twice their interval, by the source's own clock.
pub fn stale_sources(spec: &Value, state: &State, now: u64) -> Vec<String> {
    spec["sources"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(n, src)| {
            let Some(expect) = src["expect_s"].as_f64() else {
                return false;
            };
            state
                .readings
                .get(*n)
                .and_then(|r| r.at_ms)
                .is_some_and(|at| now.saturating_sub(at) as f64 > expect * 2000.0)
        })
        .map(|(n, _)| n.clone())
        .collect()
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The one supervisor of a dashboard directory: whoever holds `supervisor.lock` refreshes, and a
/// second process waits for the first to go. A coordinator restart hands over through the lock.
pub struct Lock(#[allow(dead_code)] std::fs::File);

pub fn try_lock(dir: &Path) -> Result<Option<Lock>, String> {
    use std::os::fd::AsRawFd;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("supervisor.lock"))
        .map_err(|e| e.to_string())?;
    // SAFETY: flock on a descriptor this function owns; the lock lives as long as the file.
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    Ok((rc == 0).then_some(Lock(f)))
}

/// Run passes every `every` until `stop`, holding the directory's lock while it does.
pub fn run(env: &Env, every: Duration, stop: &AtomicBool) {
    let mut lock = None;
    let mut said = false;
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    while !stop.load(Ordering::Relaxed) {
        if lock.is_none() {
            match try_lock(&env.dir) {
                Ok(Some(l)) => {
                    log(
                        env,
                        "-",
                        &format!(
                            "supervising {} (pid {})",
                            env.dir.display(),
                            std::process::id()
                        ),
                    );
                    lock = Some(l);
                }
                Ok(None) if !said => {
                    log(env, "-", "another supervisor holds the lock; waiting");
                    said = true;
                }
                Ok(None) => {}
                Err(why) if !said => {
                    eprintln!("dash: {why}");
                    said = true;
                }
                Err(_) => {}
            }
        }
        if lock.is_some() {
            for id in list(&env.dir) {
                match pass(env, &id, now_ms()) {
                    Ok(_) => {
                        failed.remove(&id);
                    }
                    Err(why) if failed.get(&id) != Some(&why) => {
                        log(env, &id, &format!("pass failed: {why}"));
                        failed.insert(id, why);
                    }
                    Err(_) => {}
                }
            }
        }
        let mut slept = Duration::ZERO;
        while slept < every && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            slept += Duration::from_millis(250);
        }
    }
}

/// [`run`] on a thread of its own, for the room coordinator.
pub fn spawn(
    env: Env,
    every: Duration,
    stop: Arc<AtomicBool>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("letibot-dash".into())
        .spawn(move || run(&env, every, &stop))
}

#[cfg(test)]
mod tests;
