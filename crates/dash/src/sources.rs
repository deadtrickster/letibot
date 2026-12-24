//! Reading one source. Every reading carries `at`, the source's own clock (a log's mtime, a row's
//! update time, a poll's answer time), never the refresher's, so a silent source cannot look fresh.
//! A source that tracks work also says when that work `ended`, which freezes a dashboard it owns.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use letibot_tokencore::store::{Store, TodoItem, TodoStatus, split};
use serde_json::{Map, Value, json};

use crate::parse;

/// The most of a log's end that is read each pass.
const TAIL_BYTES: u64 = 64 * 1024;

/// What one pass read from one source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    /// The source's own time for these fields, epoch ms. `None` when it has never spoken.
    pub at_ms: Option<u64>,
    pub fields: Map<String, Value>,
    /// Why it could not be read this pass. The last good fields stay.
    pub why: Option<String>,
    /// The work it tracks is over, in words: "the job ended with exit 0".
    pub ended: Option<String>,
}

impl Reading {
    fn failed(why: impl Into<String>) -> Reading {
        Reading {
            why: Some(why.into()),
            ..Reading::default()
        }
    }
}

/// Where the store-backed sources read from.
pub struct Ctx<'a> {
    /// The daemon's store: a split data directory, an unsplit one, or one file.
    pub store: &'a Path,
    pub now_ms: u64,
}

pub fn read(src: &Value, ctx: &Ctx<'_>) -> Reading {
    let s = |k: &str| src[k].as_str().unwrap_or_default();
    match s("kind") {
        "proc" => read_proc(src, ctx),
        "file" => read_file(Path::new(s("path")), &src["parse"]),
        "http" => read_http(src, ctx),
        "seat_job" => read_seat_job(src, ctx),
        "job" => read_job(src, ctx),
        "session" => read_session(s("session"), ctx),
        "row" => read_row(src, ctx),
        "monitor" => read_monitor(src, ctx),
        other => Reading::failed(format!("unknown source kind {other:?}")),
    }
}

/// `/proc/<pid>/stat`'s start time: with the pid, the pair that survives pid reuse.
pub fn proc_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 2..];
    rest.split(' ').nth(19)?.parse().ok()
}

/// Is this exact process still there, and not a zombie.
pub fn alive(pid: u32, start: Option<u64>) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    let rest = &stat[close + 2..];
    if rest.starts_with('Z') || rest.starts_with('X') {
        return false;
    }
    let have: Option<u64> = rest.split(' ').nth(19).and_then(|s| s.parse().ok());
    start.is_none_or(|want| have == Some(want))
}

fn start_of(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn read_proc(src: &Value, ctx: &Ctx<'_>) -> Reading {
    let pid = src["pid"].as_u64().unwrap_or(0) as u32;
    let live = alive(pid, start_of(&src["start"]));
    let mut fields = Map::new();
    fields.insert("alive".into(), json!(live));
    Reading {
        at_ms: Some(ctx.now_ms),
        fields,
        why: None,
        ended: (!live).then(|| format!("process {pid} ended")),
    }
}

fn mtime_ms(path: &Path) -> Option<u64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(m.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

/// The end of a file, at most [`TAIL_BYTES`], as text.
pub fn tail(path: &Path) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let from = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity((len - from) as usize);
    f.read_to_end(&mut buf)?;
    Ok((String::from_utf8_lossy(&buf).into_owned(), len))
}

fn read_file(path: &Path, parse: &Value) -> Reading {
    match tail(path) {
        Ok((text, len)) => {
            let mut fields = parse::tail_fields(&text, parse);
            fields.insert("size".into(), json!(len));
            Reading {
                at_ms: mtime_ms(path),
                fields,
                ..Reading::default()
            }
        }
        Err(e) => Reading::failed(format!("{}: {e}", path.display())),
    }
}

/// `http://host:port/path`. No TLS: the sources this reads are on the LAN.
fn read_http(src: &Value, ctx: &Ctx<'_>) -> Reading {
    let url = src["url"].as_str().unwrap_or_default();
    let Some(rest) = url.strip_prefix("http://") else {
        return Reading::failed(format!("{url}: only http:// is read"));
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let authority = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    let mut endpoint = match letibot_http::Endpoint::parse(&authority) {
        Ok(e) => e,
        Err(why) => return Reading::failed(why),
    };
    let timeout = Duration::from_secs_f64(src["timeout_s"].as_f64().unwrap_or(10.0).max(1.0));
    endpoint.read_timeout = timeout;
    endpoint.connect_timeout = timeout;
    let body = match letibot_http::get(&endpoint, path).and_then(|b| b.read_to_string()) {
        Ok(b) => b,
        Err(e) => return Reading::failed(format!("{url}: {e}")),
    };
    let doc: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return Reading::failed(format!("{url}: not JSON: {e}")),
    };
    let mut fields = Map::new();
    for (name, ptr) in src["fields"].as_object().into_iter().flatten() {
        if let Some(v) = ptr.as_str().and_then(|p| doc.pointer(p)) {
            fields.insert(name.clone(), v.clone());
        }
    }
    Reading {
        at_ms: Some(ctx.now_ms),
        fields,
        ..Reading::default()
    }
}

/// The store, read-only. `folder` picks a split store's project file, for the per-project tables.
pub fn open_store(store: &Path, folder: Option<&str>) -> Result<Store, String> {
    let shown = |e: letibot_tokencore::store::StoreError| format!("{}: {e}", store.display());
    if store.is_file() {
        return Store::open_reader(store).map_err(shown);
    }
    if store.join(split::SHARED_FILE).is_file() {
        let key = folder
            .map(letibot_tokencore::migrate_split::project_key)
            .unwrap_or_else(|| "000000000000".into());
        return Store::open_set_reader(store, &key).map_err(shown);
    }
    let legacy = store.join(split::LEGACY_FILE);
    if legacy.is_file() {
        return Store::open_reader(&legacy).map_err(shown);
    }
    Err(format!("no store at {}", store.display()))
}

/// A job's end in words, from the state the row settled with.
fn ended_words(state: &str) -> String {
    match state.strip_prefix("exited ") {
        Some(code) => format!("the job ended with exit {code}"),
        None => format!("the job ended: {state}"),
    }
}

fn read_seat_job(src: &Value, ctx: &Ctx<'_>) -> Reading {
    let seat = src["seat"].as_str().unwrap_or_default();
    let handle = src["handle"].as_str().unwrap_or_default();
    let rows =
        open_store(ctx.store, None).and_then(|s| s.seat_jobs(seat).map_err(|e| e.to_string()));
    let job = match rows {
        Ok(rows) => rows.into_iter().find(|j| j.handle == handle),
        Err(why) => return Reading::failed(why),
    };
    let Some(job) = job else {
        return Reading::failed(format!("seat {seat} has no job {handle}"));
    };
    let mut r = Reading::default();
    let log = Path::new(&job.log);
    let log_path = src["log"].as_str().map(Path::new).unwrap_or(log);
    if let Ok((text, len)) = tail(log_path) {
        r.fields = parse::tail_fields(&text, &src["parse"]);
        r.fields.insert("produced".into(), json!(len));
    }
    // A row left `running` by a bridge that died is settled by the process table.
    let state = if job.state == "running" && !alive(job.pid, Some(job.start)) {
        "lost".to_string()
    } else {
        job.state.clone()
    };
    let running = state == "running";
    let ended_ms = (job.ended_ms > 0).then_some(job.ended_ms as u64);
    let end = ended_ms.unwrap_or(ctx.now_ms);
    r.fields.insert("state".into(), json!(state));
    r.fields.insert("running".into(), json!(running));
    r.fields.insert(
        "exit".into(),
        state
            .strip_prefix("exited ")
            .and_then(|c| c.parse::<i64>().ok())
            .map_or(Value::Null, |c| json!(c)),
    );
    r.fields.insert(
        "elapsed_s".into(),
        json!(end.saturating_sub(job.started_ms.max(0) as u64) / 1000),
    );
    r.fields.insert(
        "name".into(),
        json!(if job.name.is_empty() {
            &job.command
        } else {
            &job.name
        }),
    );
    r.fields.insert("command".into(), json!(job.command));
    r.fields.insert("pid".into(), json!(job.pid));
    r.at_ms = mtime_ms(log_path)
        .into_iter()
        .chain(ended_ms)
        .chain(Some(job.started_ms.max(0) as u64))
        .max();
    if !running {
        r.ended = Some(ended_words(&state));
    }
    r
}

/// A session's workspace, which names its project file in a split store.
fn workspace_of(ctx: &Ctx<'_>, session: &str) -> Result<String, String> {
    let s = open_store(ctx.store, None)?;
    match s.session(session) {
        Ok(Some(row)) => Ok(row.workspace_root),
        Ok(None) => Err(format!("no session {session}")),
        Err(e) => Err(e.to_string()),
    }
}

fn read_job(src: &Value, ctx: &Ctx<'_>) -> Reading {
    let session = src["session"].as_str().unwrap_or_default();
    let handle = src["handle"].as_str().unwrap_or_default();
    let store = match workspace_of(ctx, session).and_then(|w| open_store(ctx.store, Some(&w))) {
        Ok(s) => s,
        Err(why) => return Reading::failed(why),
    };
    let job = match store.jobs(session) {
        Ok(jobs) => jobs.into_iter().find(|j| j.handle == handle),
        Err(e) => return Reading::failed(e.to_string()),
    };
    let Some(job) = job else {
        return Reading::failed(format!("session {session} has no job {handle}"));
    };
    let mut r = Reading::default();
    let log = src["log"]
        .as_str()
        .map(str::to_string)
        .or(job.redirect.clone());
    if let Some(log) = &log
        && let Ok((text, _)) = tail(Path::new(log))
    {
        r.fields = parse::tail_fields(&text, &src["parse"]);
    }
    r.fields.insert("state".into(), json!(job.state));
    r.fields
        .insert("running".into(), json!(job.state == "running"));
    r.fields.insert("produced".into(), json!(job.produced));
    r.fields
        .insert("elapsed_s".into(), json!(job.elapsed_ms / 1000));
    r.fields.insert("command".into(), json!(job.command));
    r.fields.insert("name".into(), json!(job.command));
    r.at_ms = store
        .job_updated_ms(session, handle)
        .ok()
        .flatten()
        .into_iter()
        .chain(log.as_deref().and_then(|l| mtime_ms(Path::new(l))))
        .max();
    if job.state != "running" {
        r.ended = Some(ended_words(&job.state));
    }
    r
}

fn read_session(session: &str, ctx: &Ctx<'_>) -> Reading {
    let row = match open_store(ctx.store, None)
        .and_then(|s| s.session(session).map_err(|e| e.to_string()))
    {
        Ok(Some(row)) => row,
        Ok(None) => return Reading::failed(format!("no session {session}")),
        Err(why) => return Reading::failed(why),
    };
    let mut r = Reading::default();
    let archived = row.archived_ms.is_some();
    let state = if archived { "archived" } else { "open" };
    r.fields.insert("state".into(), json!(state));
    r.fields.insert(
        "title".into(),
        json!(row.title.clone().unwrap_or_else(|| session.to_string())),
    );
    r.fields.insert("model".into(), json!(row.model_id));
    r.fields.insert("items".into(), json!(row.items));
    r.fields
        .insert("context_tokens".into(), json!(row.context_tokens));
    r.fields.insert(
        "idle_s".into(),
        json!(
            ctx.now_ms
                .saturating_sub(row.last_activity_ms.max(0) as u64)
                / 1000
        ),
    );
    r.at_ms = Some(row.last_activity_ms.max(0) as u64);
    if archived {
        r.ended = Some(match row.archived_reason {
            Some(why) => format!("the session was archived: {why}"),
            None => "the session was archived".into(),
        });
    }
    r
}

fn status_word(s: TodoStatus) -> &'static str {
    match s {
        TodoStatus::Pending => "pending",
        TodoStatus::InProgress => "in_progress",
        TodoStatus::Completed => "completed",
        TodoStatus::Postponed => "postponed",
        TodoStatus::Cancelled => "cancelled",
    }
}

/// A board row by its exact words, on a seat's board or a session's.
fn read_row(src: &Value, ctx: &Ctx<'_>) -> Reading {
    let content = src["content"].as_str().unwrap_or_default();
    let rows: Result<Vec<TodoItem>, String> =
        match (src["seat"].as_str(), src["session"].as_str()) {
            (Some(seat), _) => open_store(ctx.store, None)
                .and_then(|s| s.seat_todos(seat).map_err(|e| e.to_string())),
            (None, Some(session)) => workspace_of(ctx, session)
                .and_then(|w| open_store(ctx.store, Some(&w)))
                .and_then(|s| s.todos(session).map_err(|e| e.to_string())),
            (None, None) => Err("a row source names a seat or a session".into()),
        };
    let rows = match rows {
        Ok(rows) => rows,
        Err(why) => return Reading::failed(why),
    };
    let Some(row) = rows.iter().find(|r| r.content == content) else {
        // A row that left the board is the work leaving it.
        return Reading {
            at_ms: Some(ctx.now_ms),
            fields: Map::from_iter([("status".to_string(), json!("gone"))]),
            why: None,
            ended: Some("the row left the board".into()),
        };
    };
    let status = status_word(row.status);
    let mut r = Reading {
        at_ms: Some(ctx.now_ms),
        ..Reading::default()
    };
    r.fields.insert("status".into(), json!(status));
    r.fields.insert("content".into(), json!(row.content));
    r.fields.insert(
        "done".into(),
        json!(
            rows.iter()
                .filter(|r| r.status == TodoStatus::Completed)
                .count()
        ),
    );
    r.fields.insert("total".into(), json!(rows.len()));
    if matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled) {
        r.ended = Some(format!("the row is {status}"));
    }
    r
}

fn read_monitor(src: &Value, ctx: &Ctx<'_>) -> Reading {
    let session = src["session"].as_str().unwrap_or_default();
    let name = src["name"].as_str().unwrap_or_default();
    let mon = workspace_of(ctx, session)
        .and_then(|w| open_store(ctx.store, Some(&w)))
        .and_then(|s| s.monitors_of(session).map_err(|e| e.to_string()))
        .map(|m| m.into_iter().find(|m| m.name == name));
    let m = match mon {
        Ok(Some(m)) => m,
        Ok(None) => return Reading::failed(format!("session {session} has no monitor {name}")),
        Err(why) => return Reading::failed(why),
    };
    let mut r = Reading {
        at_ms: Some(m.updated_ms),
        ..Reading::default()
    };
    r.fields.insert("live".into(), json!(m.live));
    r.fields.insert("name".into(), json!(m.name));
    r.fields
        .insert("state".into(), json!(if m.live { "live" } else { "ended" }));
    r.fields.insert(
        "age_s".into(),
        json!(ctx.now_ms.saturating_sub(m.declared_ms) / 1000),
    );
    if !m.live {
        r.ended = Some(format!("the monitor {name} ended"));
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_by_its_pair_and_a_wrong_start_is_another_process() {
        let me = std::process::id();
        let start = proc_start(me).expect("our own start time");
        assert!(alive(me, Some(start)));
        assert!(alive(me, None));
        assert!(!alive(me, Some(start + 1)));
        assert!(!alive(u32::MAX - 1, None));
    }

    #[test]
    fn a_file_reading_is_timed_by_its_mtime_not_the_pass() {
        let dir = std::env::temp_dir().join(format!("dash-src-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("x.log");
        std::fs::write(&log, "  5,000  50%  2.00MB/s  0:00:30\r").unwrap();
        let r = read(
            &json!({"kind": "file", "path": log, "parse": "rsync-progress2"}),
            &Ctx {
                store: &dir,
                now_ms: 1,
            },
        );
        assert_eq!(r.fields["percent"], 50);
        assert_eq!(r.at_ms, mtime_ms(&log));
        let gone = read(
            &json!({"kind": "file", "path": dir.join("nope")}),
            &Ctx {
                store: &dir,
                now_ms: 1,
            },
        );
        assert!(gone.why.unwrap().contains("nope"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_seat_job_row_is_read_with_its_log_and_its_end() {
        use letibot_tokencore::store::SeatJob;
        let dir = std::env::temp_dir().join(format!("dash-seat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("sessions.db");
        let store = Store::open(&db).unwrap();
        let log = dir.join("j1.log");
        std::fs::write(&log, "  1,000  10%  1.00MB/s  0:01:00\r").unwrap();
        let mut job = SeatJob {
            handle: "j1".into(),
            command: "rsync a b".into(),
            cwd: "/".into(),
            name: "copy".into(),
            pid: std::process::id(),
            start: proc_start(std::process::id()).unwrap(),
            log: log.display().to_string(),
            state: "running".into(),
            started_ms: 1_000,
            ended_ms: 0,
            elapsed_ms: 0,
            produced: 0,
        };
        store.put_seat_job("cc@t", &job).unwrap();
        let src =
            json!({"kind": "seat_job", "seat": "cc@t", "handle": "j1", "parse": "rsync-progress2"});
        let ctx = Ctx {
            store: &db,
            now_ms: 9_000,
        };
        let r = read(&src, &ctx);
        assert_eq!(r.why, None);
        assert_eq!(r.fields["percent"], 10);
        assert_eq!(r.fields["running"], true);
        assert_eq!(r.ended, None);
        job.state = "exited 0".into();
        job.ended_ms = 5_000;
        store.put_seat_job("cc@t", &job).unwrap();
        let r = read(&src, &ctx);
        assert_eq!(r.fields["exit"], 0);
        assert_eq!(r.ended.as_deref(), Some("the job ended with exit 0"));
        // Running by the row, gone from the process table: the job is lost, and over.
        job.state = "running".into();
        job.start += 1;
        store.put_seat_job("cc@t", &job).unwrap();
        assert_eq!(read(&src, &ctx).fields["state"], "lost");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
