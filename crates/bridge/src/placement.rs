//! `leticode_start` with `needs`: ask the box's placement service where the session starts, then
//! start it there. With no service on the socket the start goes as it always did, said once.

use std::path::{Path, PathBuf};
use std::time::Duration;

use letibot_placement::wire::{Answer, Call, call};
use serde_json::{Value, json};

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
