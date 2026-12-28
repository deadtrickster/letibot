//! qwen4, the little fast brain: asked only for the ladder's close call, and only to pick one of
//! the candidates the ladder left. The answer is one line, parsed strictly; anything else leaves
//! rule 9's winner standing.

use std::collections::BTreeMap;
use std::time::Duration;

use letibot_placement::{Candidate, Placed, Request, Snapshot};
use serde_json::{Value, json};

use super::journal::Learned;

/// One call's patience: a short wait for the first token and the decode of a one-line answer.
pub const TIMEOUT: Duration = Duration::from_secs(2);

/// The door asked, unless `LETIBOT_PLACEMENT_BRAIN` names another or says `off`.
pub const DOOR: &str = "qwen4";

pub const BRAIN_ENV: &str = "LETIBOT_PLACEMENT_BRAIN";

/// Disagreeing choices that ended badly in a row before qwen4 is turned off for a need class.
pub const WORSE_IN_A_ROW: u32 = 2;

pub const SYSTEM: &str = "You choose where a letibot session starts. Answer exactly one line: \
                          `<door> <host>`. Choose only from the list. If none fits, answer `NONE`.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Timeout,
    Failed(String),
}

/// The model behind the brain: a system and a user message in, its raw text out.
pub trait Brain: Send + Sync {
    fn ask(&self, system: &str, user: &str) -> Result<String, Asked>;
}

/// A chat-completions door, thinking off, sixteen tokens.
pub struct Door {
    pub url: String,
    pub model: String,
    pub timeout: Duration,
}

impl Brain for Door {
    fn ask(&self, system: &str, user: &str) -> Result<String, Asked> {
        let body = json!({
            "model": self.model,
            "messages": [{"role": "system", "content": system},
                         {"role": "user", "content": user}],
            "max_tokens": 16,
            "temperature": 0,
            "stream": false,
            letibot_provider::presets::REASONING_BUDGET_FIELD: 0,
        });
        let agent = letibot_provider::agent::build(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_connect(Some(self.timeout))
                .timeout_global(Some(self.timeout))
                .build(),
        );
        let resp = agent
            .post(&self.url)
            .send_json(&body)
            .map_err(|e| match e {
                ureq::Error::Timeout(_) => Asked::Timeout,
                e => Asked::Failed(e.to_string()),
            })?;
        if !resp.status().is_success() {
            return Err(Asked::Failed(format!("http {}", resp.status().as_u16())));
        }
        let v: Value = resp.into_body().read_json().map_err(|e| match e {
            ureq::Error::Timeout(_) => Asked::Timeout,
            e => Asked::Failed(e.to_string()),
        })?;
        v["choices"][0]["message"]["content"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Asked::Failed("no message in the answer".into()))
    }
}

/// The brain this box asks: the `qwen4` door of `providers.toml` (or the one the env names), or
/// none when it is off or not declared.
pub fn of_this_box(declared: &super::readers::Declared) -> Option<Door> {
    let name = std::env::var(BRAIN_ENV).unwrap_or_else(|_| DOOR.into());
    if name.trim().eq_ignore_ascii_case("off") || name.trim().is_empty() {
        return None;
    }
    let d = declared
        .doors
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(name.trim()))?;
    Some(Door {
        url: d.url.clone(),
        model: d.model.clone(),
        timeout: TIMEOUT,
    })
}

/// Why a pick did not stand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    None,
    OffList(String),
}

/// The one line, strictly: `<door> <host>` from the list, or `NONE`. `local` is this box's name,
/// which a candidate with no host means.
pub fn parse(raw: &str, candidates: &[Candidate], local: &str) -> Result<Candidate, Refused> {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let [line] = lines.as_slice() else {
        return Err(Refused::OffList(raw.trim().to_string()));
    };
    let line = line.trim_matches('`').trim();
    if line == "NONE" {
        return Err(Refused::None);
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let [door, host] = words.as_slice() else {
        return Err(Refused::OffList(line.to_string()));
    };
    let host_of = |c: &Candidate| c.host.clone().unwrap_or_else(|| local.to_string());
    candidates
        .iter()
        .find(|c| c.door.eq_ignore_ascii_case(door) && host_of(c).eq_ignore_ascii_case(host))
        .cloned()
        .ok_or_else(|| Refused::OffList(line.to_string()))
}

fn opt<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or("-".into(), |x| x.to_string())
}

/// The user message: the needs as words, a table of the candidates, one line of history. No
/// brief, no session id, no address.
pub fn prompt(snap: &Snapshot, req: &Request, base: &Placed, learned: &Learned) -> String {
    let mut out = format!("Needs: {}.\n\nCandidates:\n", req.needs.words());
    out.push_str(
        "door | model | window | seats taken/cap | tps | price | fail | host | cores | spare | \
         reserve | flags | placed\n",
    );
    for c in &base.candidates {
        let host = c.host.clone().unwrap_or_else(|| snap.local.clone());
        let d = snap.door(&c.door);
        let seats = d.map(|d| snap.seats(&d.pool)).unwrap_or_default();
        let h = snap.host(&host);
        out.push_str(&format!(
            "{} | {} | {} | {}/{} | {} | {} | {} | {} | {} | {} | {} | {} | {}\n",
            c.door,
            d.map_or("-".into(), |d| d.model.clone()),
            opt(d.and_then(|d| d.window).map(|w| format!("{}k", w / 1024))),
            opt(seats.taken),
            opt(seats.cap),
            opt(d.and_then(|d| d.tps).map(|t| format!("{t:.0}"))),
            opt(d.and_then(|d| d.price)),
            opt(d
                .and_then(|d| d.fail_rate)
                .map(|f| format!("{:.0}%", f * 100.0))),
            host,
            opt(h.and_then(|h| h.cores)),
            opt(h.and_then(|h| h.spare).map(|s| format!("{s:.0}"))),
            h.map_or(0, |h| h.reserve),
            h.map_or(String::new(), |h| h.flags.join(",")),
            h.map_or(0, |h| h.placed),
        ));
    }
    let history: Vec<String> = learned
        .similar(req.needs.need_class(), 10)
        .iter()
        .map(|s| {
            format!(
                "{} {} {}",
                s.door,
                s.host,
                s.ended.as_deref().unwrap_or("running")
            )
        })
        .collect();
    out.push_str(&format!(
        "\nHistory ({} starts): {}\n",
        req.needs.need_class(),
        if history.is_empty() {
            "none".into()
        } else {
            history.join("; ")
        }
    ));
    out
}

/// Ask once, and once more on a timeout. The word on failure is what the start row carries.
pub fn ask(brain: &dyn Brain, user: &str) -> Result<String, String> {
    match brain.ask(SYSTEM, user) {
        Ok(s) => Ok(s),
        Err(Asked::Timeout) => brain
            .ask(SYSTEM, user)
            .map_err(|_| "qwen4_unavailable".to_string()),
        Err(Asked::Failed(_)) => Err("qwen4_unavailable".into()),
    }
}

/// Scores qwen4's disagreements with rule 9 by how the session's next turn ended, and turns it off
/// for a need class after [`WORSE_IN_A_ROW`] worse ones, until the operator re-arms it.
#[derive(Debug, Default)]
pub struct Gate {
    pub off: BTreeMap<String, String>,
    streak: BTreeMap<String, u32>,
    scored: super::journal::Scored,
}

impl Gate {
    pub fn is_off(&self, need: &str) -> bool {
        self.off.contains_key(need)
    }

    pub fn rearm(&mut self, need: &str) -> bool {
        self.streak.remove(need);
        self.off.remove(need).is_some()
    }

    /// Score what ended since the last call. Answers the lines to say, once each.
    pub fn score(&mut self, learned: &Learned) -> Vec<String> {
        let mut said = Vec::new();
        for s in &learned.starts {
            let id = format!("{}@{}", s.key, s.ts_ms);
            if s.decided_by != "qwen4" || s.ladder.is_none() || self.scored.contains(&id) {
                continue;
            }
            let Some(ended) = &s.ended else { continue };
            self.scored.insert(id);
            let streak = self.streak.entry(s.need.clone()).or_default();
            if ended == "ok" {
                *streak = 0;
                continue;
            }
            *streak += 1;
            if *streak >= WORSE_IN_A_ROW && !self.off.contains_key(&s.need) {
                let why = format!(
                    "qwen4 off for `{}` starts: {} of its choices against rule 9 in a row ended \
                     badly (last: {} on {}). `placement.rearm` turns it back on",
                    s.need, streak, ended, s.door
                );
                self.off.insert(s.need.clone(), why.clone());
                said.push(why);
            }
        }
        said
    }
}

#[cfg(test)]
mod tests;
