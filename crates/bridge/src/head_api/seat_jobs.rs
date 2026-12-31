//! A Claude Code seat's jobs and their output (`docs/seat-job-output.md`): what the operator's
//! `seat_job_start` ran, what the row waiting on it is, and the bytes it has written since. The
//! output is a file under the seat-jobs rundir, so this server reads it - by the stored path, and
//! only after [`seat_job_log`] says the path is the seat's own log. The wire half of the same read
//! is the daemon's (`SessionEvent::SeatJobOutput`), and the two answer one shape.

use std::collections::HashMap;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use letibot_tokencore::store::{SeatJob, TodoCondition, TodoItem, TodoNeed, masked_command};
use letibot_tools::exec::procs;
use letibot_tools::exec::seat_log::{FileWindow, progress_lines, seat_job_log, tail_file};
use serde_json::{Value, json};

use super::seats::{
    self, boards, canonical_id, find_seat, no_seat_said, seat_board_key, seat_here, seat_job_rows,
    seat_kind,
};
use super::{Server, api_error, query_flag, query_number, reply, room_error};

/// The window one answer carries: the size a session's live job output is cut to as well, so the
/// two surfaces of the one pane page alike.
pub const OUTPUT_WINDOW: usize = 16 * 1024;

/// How many jobs the listing answers with when nothing asks for another count.
pub const JOBS_DEFAULT: usize = 50;
/// The most jobs one listing may name.
pub const JOBS_MAX: usize = 500;

/// How often a follow stream looks at the log file for new bytes.
const FOLLOW_POLL: Duration = Duration::from_millis(200);
/// How often it re-reads the store for the job's ending: the row moves once, in another process,
/// and a file that has stopped growing is not a job that ended.
const FOLLOW_STATE_POLL: Duration = Duration::from_secs(1);
/// How long a quiet follow stream may go before the keepalive comment.
const FOLLOW_KEEPALIVE: Duration = Duration::from_secs(15);

/// `GET /v1/seats/{id}/jobs?limit=N` (owner-only): a Claude Code seat's jobs, newest first, each
/// with its command line masked and the board rows waiting on it.
pub fn list_route(stream: &mut TcpStream, server: &Server, id: &str, path_and_query: &str) {
    let Some(seat) = resolve(stream, server, id) else {
        return;
    };
    let limit = match query_number::<usize>(path_and_query, "limit") {
        Ok(v) => v.unwrap_or(JOBS_DEFAULT).clamp(1, JOBS_MAX),
        Err(why) => return api_error(stream, 400, "bad_query", &why),
    };
    let Ok(store) = crate::store::open_read(&server.store, "seat_job", None) else {
        return api_error(
            stream,
            503,
            "no_store",
            "this box has no store to read a seat's jobs from",
        );
    };
    let mut jobs = seat_job_rows(&store, &seat.key, &seat.handle);
    // Newest first: the job a person opens is the one that just ran.
    jobs.sort_by(|a, b| {
        b.started_ms
            .cmp(&a.started_ms)
            .then(a.handle.cmp(&b.handle))
    });
    jobs.truncate(limit);
    let waiting = waiting_on(&seat.rows);
    let now = super::now_ms() as i64;
    let jobs_json: Vec<Value> = jobs
        .iter()
        .map(|j| job_json(&j.handle, j, now, &waiting))
        .collect();
    reply::json(
        stream,
        200,
        None,
        &json!({ "seat": seat.seat, "jobs": jobs_json }),
    );
}

/// `GET /v1/seats/{id}/jobs/{handle}/output?from=N[&follow=1]` (owner-only): one window of the
/// job's output. `from=0` is the tail; any other offset walks forward from there. `follow=1`
/// answers the same window as server-sent events - `event: output` on every change, `event: end`
/// when the job has ended and every byte it wrote has gone out.
pub fn output_route(
    stream: &mut TcpStream,
    server: &Server,
    id: &str,
    handle: &str,
    path_and_query: &str,
) {
    let Some(seat) = resolve(stream, server, id) else {
        return;
    };
    let offset = match query_number::<u64>(path_and_query, "from") {
        Ok(v) => v.unwrap_or(0),
        Err(why) => return api_error(stream, 400, "bad_query", &why),
    };
    let job = match job_row(server, &seat.key, &seat.handle, handle) {
        Ok(j) => j,
        Err((status, code, why)) => return api_error(stream, status, code, &why),
    };
    let path = match seat_job_log(&job.handle, &job.log) {
        Ok(p) => p,
        Err(why) => return api_error(stream, 403, "log_outside_rundir", &why),
    };
    if query_flag(path_and_query, "follow") {
        return follow(stream, server, &seat, handle, &path, offset);
    }
    let window = tail_file(&path.to_string_lossy(), offset, OUTPUT_WINDOW);
    reply::json(
        stream,
        200,
        None,
        &output_json(&seat.seat, &job, window.as_ref()),
    );
}

/// The seat a route names, checked for the three things every read needs: the coordinator knows
/// it, it is a Claude Code seat (a session's jobs are its own, in the `job` table, read on the
/// wire), and this store holds it. `None` after the refusal has been written.
fn resolve(stream: &mut TcpStream, server: &Server, id: &str) -> Option<SeatRef> {
    let row = match find_seat(server, id) {
        Ok(Some(row)) => row,
        Ok(None) => {
            api_error(stream, 404, "no_seat", &no_seat_said(id));
            return None;
        }
        Err(why) => {
            room_error(stream, &why);
            return None;
        }
    };
    let Some(kind) = seat_kind(&row) else {
        api_error(stream, 404, "no_seat", &no_seat_said(id));
        return None;
    };
    if kind != "cc-seat" {
        api_error(
            stream,
            404,
            "no_jobs",
            &format!(
                "`{id}` is a session, not a Claude Code seat: a session's own jobs are read on \
                 the wire, and `seat_job` holds no row for it"
            ),
        );
        return None;
    }
    let all = boards(server);
    let host = seats::seat_host();
    if !seat_here(server, &row, kind, &all, &host) {
        api_error(
            stream,
            404,
            "no_jobs",
            &format!(
                "`{id}` is on `{}`; this store holds no jobs for it",
                seats::seat_box(&row, &host)
            ),
        );
        return None;
    }
    Some(SeatRef {
        key: seat_board_key(&row, &all),
        handle: row["id"].as_str().unwrap_or("").to_string(),
        seat: canonical_id(&row),
        rows: seats::board_rows(kind, &row, &all, true)
            .unwrap_or(&[])
            .to_vec(),
    })
}

/// One resolved seat: the keys its jobs are read by (`key` its board's, `handle` the principal its
/// bridge speaks as), the stable id a reader addresses it by, and its board.
struct SeatRef {
    key: String,
    handle: String,
    seat: String,
    rows: Vec<TodoItem>,
}

/// One job's row from the store, or the answer a route refuses it with.
fn job_row(
    server: &Server,
    key: &str,
    handle: &str,
    wanted: &str,
) -> Result<SeatJob, (u16, &'static str, String)> {
    if !wanted
        .strip_prefix('j')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err((
            404,
            "no_job",
            format!("`{wanted}` is not a job handle; the handles are `j…`"),
        ));
    }
    let Ok(store) = crate::store::open_read(&server.store, "seat_job", None) else {
        return Err((
            503,
            "no_store",
            "this box has no store to read a seat's jobs from".to_string(),
        ));
    };
    match seat_job_rows(&store, key, handle)
        .into_iter()
        .find(|j| j.handle == wanted)
    {
        Some(j) => Ok(j),
        None => Err((
            404,
            "no_job",
            format!("no job `{wanted}` on this seat; `GET /v1/seats/{{id}}/jobs` lists them"),
        )),
    }
}

/// The rows on a board that wait on a job, by the handle they name.
fn waiting_on(rows: &[TodoItem]) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for r in rows.iter().filter(|r| seats::is_open(r)) {
        let mut named: Vec<&str> = Vec::new();
        if let Some(TodoCondition::Job { handle }) = &r.when {
            named.push(handle);
        }
        for n in &r.needs {
            if let TodoNeed::Job { handle } = n {
                named.push(handle);
            }
        }
        for h in named {
            let titles = out.entry(h.to_string()).or_default();
            if !titles.contains(&r.content) {
                titles.push(r.content.clone());
            }
        }
    }
    out
}

/// One job as the listing spells it: the command line with its env values masked, the log by its
/// base name (the path stays on the box), and the live word beside the stored one.
fn job_json(
    handle: &str,
    job: &SeatJob,
    now: i64,
    waiting: &HashMap<String, Vec<String>>,
) -> Value {
    let running = job.state == "running" && procs::alive_edge(job.pid, job.start);
    let log = seat_job_log(&job.handle, &job.log).ok();
    let produced = match (running, log.as_deref()) {
        (true, Some(path)) => std::fs::metadata(path)
            .map(|m| m.len())
            .unwrap_or(job.produced),
        _ => job.produced,
    };
    let elapsed_ms = match running {
        true => (now - job.started_ms).max(0) as u64,
        false => job.elapsed_ms,
    };
    json!({
        "handle": job.handle,
        "name": job.name,
        "command": masked_command(&job.command),
        "cwd": job.cwd,
        "state": job.state,
        "running": running,
        "started_ms": job.started_ms,
        "ended_ms": job.ended_ms,
        "elapsed_ms": elapsed_ms,
        "produced": produced,
        "log": log
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string(),
        "wait_rows": waiting.get(handle).cloned().unwrap_or_default(),
    })
}

/// One window of a job's output as the answer spells it, `missing` saying the file is not there
/// rather than that nothing was written.
fn output_json(seat: &str, job: &SeatJob, window: Option<&FileWindow>) -> Value {
    let running = job.state == "running" && procs::alive_edge(job.pid, job.start);
    let (from, to, produced, lines, next) = match window {
        Some(w) => (
            w.from,
            w.to,
            w.produced,
            progress_lines(&w.text),
            (w.to < w.produced).then_some(w.to),
        ),
        None => (0, 0, 0, Vec::new(), None),
    };
    json!({
        "seat": seat,
        "job": job.handle,
        "name": job.name,
        "command": masked_command(&job.command),
        "state": job.state,
        "running": running,
        "produced": produced,
        "from": from,
        "to": to,
        "dropped": from,
        "lines": lines,
        "next": next,
        "missing": window.is_none(),
    })
}

/// The follow stream: the window as asked, then every new byte as it lands, and `event: end` once
/// the job has ended and everything it wrote has been sent.
fn follow(
    stream: &mut TcpStream,
    server: &Server,
    seat: &SeatRef,
    handle: &str,
    path: &std::path::Path,
    offset: u64,
) {
    if reply::sse_head(stream).is_err() {
        return;
    }
    let seat_name = seat.seat.as_str();
    let path_text = path.to_string_lossy().into_owned();
    let mut row: Option<SeatJob> = None;
    let mut sent_to: Option<u64> = None;
    let mut ask = offset;
    let mut fresh = true;
    let mut looked: Option<Instant> = None;
    let mut beat_at = Instant::now() + FOLLOW_KEEPALIVE;
    loop {
        if looked.is_none_or(|at| at.elapsed() >= FOLLOW_STATE_POLL) {
            looked = Some(Instant::now());
            match job_row(server, &seat.key, &seat.handle, handle) {
                Ok(job) => row = Some(job),
                Err((_, _, why)) => {
                    let end = json!({
                        "seat": seat_name, "job": handle, "running": false,
                        "state": row.as_ref().map(|j| j.state.clone()).unwrap_or_default(),
                        "produced": sent_to.unwrap_or(0), "gone": true, "said": why,
                    });
                    let _ = crate::browser::http::event(stream, "end", &end);
                    return;
                }
            }
        }
        let Some(job) = row.as_ref() else {
            return;
        };
        let window = tail_file(&path_text, ask, OUTPUT_WINDOW);
        let send = match (&window, sent_to) {
            (Some(_), None) => true,
            (Some(w), Some(at)) => w.to > at,
            (None, None) => fresh,
            (None, Some(_)) => false,
        };
        if send {
            if let Some(w) = &window {
                sent_to = Some(w.to);
                ask = w.to;
            } else {
                sent_to = Some(0);
            }
            let body = output_json(seat_name, job, window.as_ref());
            if crate::browser::http::event(stream, "output", &body).is_err() {
                return;
            }
            fresh = false;
            beat_at = Instant::now() + FOLLOW_KEEPALIVE;
        }
        let running = job.state == "running" && procs::alive_edge(job.pid, job.start);
        let produced = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if !running && sent_to.unwrap_or(0) >= produced {
            let end = json!({
                "seat": seat_name, "job": handle, "state": job.state, "running": false,
                "produced": produced,
            });
            let _ = crate::browser::http::event(stream, "end", &end);
            return;
        }
        if Instant::now() >= beat_at {
            if crate::browser::http::heartbeat(stream).is_err() {
                return;
            }
            beat_at = Instant::now() + FOLLOW_KEEPALIVE;
        }
        std::thread::sleep(FOLLOW_POLL);
    }
}
