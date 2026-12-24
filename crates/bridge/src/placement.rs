//! `leticode_start` with `needs`: ask the box's placement service where the session starts, then
//! start it there. With no service on the socket the start goes as it always did, said once.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_placement::wire::{Answer, Call, call};
use serde_json::{Value, json};

use crate::seat::Seat;

/// How long one answer may take: a start that probes hosts waits on ssh.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(30);

/// The warning code a start carries when the service was not there to ask.
pub const AWAY: &str = "placement_service_away";

/// The warning code a start carries when an explicit model or host bypassed the service.
pub const PINNED: &str = "operator_pinned";

/// What the service said about one start.
#[derive(Debug, Clone, PartialEq)]
pub enum Asked {
    Placed(Answer),
    Queued(Answer),
    Refused(String),
    /// Nothing answers on the socket, or it answered nonsense: start as today.
    Away(String),
}

/// The box socket this bridge asks.
pub fn socket() -> PathBuf {
    letibot_harnessd::placement_service::socket_path()
}

/// Ask for a start. `requester` is this bridge's seat, never the caller's words.
pub fn ask(socket: &Path, worktree: &str, needs: &Value, mode: &str, requester: &str) -> Asked {
    let c = Call::Start {
        worktree: worktree.to_string(),
        needs: needs.clone(),
        mode: mode.to_string(),
        requester: requester.to_string(),
        seat: Default::default(),
        sticky: None,
    };
    match call(socket, &c, ANSWER_WITHIN) {
        Err(e) => Asked::Away(format!(
            "no placement service answered on {} ({e}), so this start went as it would without \
             `needs`: the daemon's default model, on this box",
            socket.display()
        )),
        Ok(a) if a.ok && a.outcome == "placed" && a.door.is_some() => Asked::Placed(a),
        Ok(a) if a.ok && a.outcome == "queued" && a.hold.is_some() => Asked::Queued(a),
        Ok(a) if a.outcome == "refused" => Asked::Refused(a.why),
        Ok(a) => Asked::Away(format!(
            "the placement service on {} answered `{}`, which this bridge does not read, so this \
             start went as it would without `needs`",
            socket.display(),
            a.outcome
        )),
    }
}

/// Ask after a hold this bridge was told is queued or placed: no wait, one answer.
pub fn by_hold(socket: &Path, hold: &str) -> Asked {
    let c = Call::Wait {
        hold: hold.to_string(),
        timeout_ms: 0,
    };
    match call(socket, &c, ANSWER_WITHIN) {
        Err(e) => Asked::Away(format!(
            "no placement service answered on {} ({e}); the hold `{hold}` went with it, so \
             start again with `needs`",
            socket.display()
        )),
        Ok(a) if a.ok && a.outcome == "placed" && a.door.is_some() => Asked::Placed(a),
        Ok(a) if a.ok && a.outcome == "queued" => Asked::Queued(a),
        Ok(a) => Asked::Refused(if a.line.is_empty() { a.why } else { a.line }),
    }
}

/// How long a placed hold is kept for a seat that has not come back to start it.
pub const KEEP_PLACED: Duration = Duration::from_secs(30 * 60);

/// Follow a queued hold for its seat: free the row's wait with a note when it is placed or ends,
/// and keep a placed hold alive until the seat starts it or [`KEEP_PLACED`] passes.
pub fn follow(seat: Arc<Seat>, socket: PathBuf, hold: String) {
    let _ = std::thread::Builder::new()
        .name(format!("placement-{hold}"))
        .spawn(move || follow_on(&seat, &socket, &hold, Duration::from_secs(25), KEEP_PLACED));
}

pub(crate) fn follow_on(seat: &Seat, socket: &Path, hold: &str, beat: Duration, keep: Duration) {
    let mut placed_at: Option<Instant> = None;
    let mut told_overdue = false;
    loop {
        let c = Call::Wait {
            hold: hold.to_string(),
            timeout_ms: beat.as_millis() as u64,
        };
        let a = match call(socket, &c, beat + Duration::from_secs(10)) {
            Ok(a) => a,
            Err(e) => {
                seat.placement_freed(
                    hold,
                    &format!(
                        "placement {hold}: the service on {} went away ({e}), and the hold with \
                         it. Start again with `needs`",
                        socket.display()
                    ),
                );
                return;
            }
        };
        match a.outcome.as_str() {
            "placed" => match placed_at {
                None => {
                    placed_at = Some(Instant::now());
                    seat.placement_freed(
                        hold,
                        &format!(
                            "placement {hold} is placed: {}. Call `leticode_start` with \
                             `hold: \"{hold}\"` and the same worktree and brief to start it",
                            a.line
                        ),
                    );
                }
                Some(at) if at.elapsed() >= keep => {
                    cancel(socket, hold);
                    seat.say(&format!(
                        "placement {hold} was placed and not started within {} min, so its seat \
                         was given back",
                        keep.as_secs() / 60
                    ));
                    return;
                }
                Some(_) => std::thread::sleep(beat),
            },
            "queued" => {
                if !told_overdue && a.line.contains("past its bound") {
                    told_overdue = true;
                    seat.say(&format!("placement {hold}: {}", a.line));
                }
            }
            "started" => return,
            _ => {
                if placed_at.is_none() {
                    seat.placement_freed(hold, &format!("placement {hold} ended: {}", a.why));
                }
                return;
            }
        }
    }
}

/// The row a queued start waits on: the hold and the brief's first line.
pub fn row_words(hold: &str, brief: &str) -> String {
    let head: String = brief
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect();
    format!("start {hold}: {head}")
}

/// Bind a hold to the session it became. Best effort: a hold never bound lapses after the grace.
pub fn started(socket: &Path, hold: &str, session: &str) {
    let _ = call(
        socket,
        &Call::Started {
            hold: hold.to_string(),
            session: session.to_string(),
        },
        Duration::from_secs(5),
    );
}

/// Give a hold back when the start it was for failed.
pub fn cancel(socket: &Path, hold: &str) {
    let _ = call(
        socket,
        &Call::Cancel {
            hold: hold.to_string(),
        },
        Duration::from_secs(5),
    );
}

/// The brief with the build share appended, when the service set one.
pub fn brief_for(brief: &str, a: &Answer) -> String {
    match a.cargo_jobs {
        Some(j) => format!(
            "{brief}\n\n(placement: run cargo with CARGO_BUILD_JOBS={j} on {} - the spare share \
             the placement service gave this session)",
            a.host.as_deref().unwrap_or("this box")
        ),
        None => brief.to_string(),
    }
}

/// The service's decision, as a field of the start's answer.
pub fn answer_field(a: &Answer) -> Value {
    json!({
        "hold": a.hold, "door": a.door, "host": a.host, "rule": a.rule,
        "decided_by": a.decided_by, "why": a.why, "line": a.line, "cargo_jobs": a.cargo_jobs,
    })
}

/// Add a warning to a start's answer.
pub fn warn(answer: &mut Value, code: &str, said: &str) {
    eprintln!("  letibot-mcp: {said}");
    let w = json!({ "code": code, "said": said });
    match answer.get_mut("warnings").and_then(Value::as_array_mut) {
        Some(list) => list.push(w),
        None => answer["warnings"] = json!([w]),
    }
}

#[cfg(test)]
mod tests;
