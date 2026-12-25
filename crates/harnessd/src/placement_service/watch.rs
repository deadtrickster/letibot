//! Re-placement watchers (P7): a context wall, a stall, a door that stops answering, a host whose
//! probe fails. Each ends in one line to the requester; nothing is moved. A move is the
//! requester's or the operator's, through `placement.move`.

use std::collections::{BTreeMap, BTreeSet};

use letibot_placement::{Decision, Event, HoldState, Probe, Queue, Request, Snapshot, decide};

use super::journal::Learned;

/// What the watchers saw last beat, so a line is said on a change and once.
#[derive(Debug, Default)]
pub struct Watch {
    said: BTreeSet<String>,
    pools: BTreeMap<String, bool>,
    hosts: BTreeMap<String, bool>,
}

/// One line for the operator rather than a requester: a person must act on it.
pub const OPERATOR: &str = "operator";

impl Watch {
    /// One beat over the folded snapshot, the queue's bound holds and what the log learned.
    pub fn beat(
        &mut self,
        snap: &Snapshot,
        q: &Queue,
        learned: &Learned,
        key_of: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        let bound: Vec<_> = q
            .holds()
            .filter_map(|h| match &h.state {
                HoldState::Placed {
                    placed,
                    session: Some(s),
                } => Some((h, placed, s)),
                _ => None,
            })
            .collect();

        for (h, placed, session) in &bound {
            let Some(key) = key_of(session) else { continue };
            let Some((ts, fail, door)) = learned.last_bad.get(&key) else {
                continue;
            };
            if *ts < h.since_ms || !self.said.insert(format!("{}:{ts}", h.id)) {
                continue;
            }
            let line = match fail.as_str() {
                "wall" => {
                    let window = snap.door(door).and_then(|d| d.window).unwrap_or(0);
                    format!(
                        "{session} hit the context wall on {door} ({}k). {}",
                        window / 1024,
                        bigger(snap, &h.request, placed.host.as_deref(), window)
                    )
                }
                "stalled" | "loop-bound" => {
                    let window = snap.door(door).and_then(|d| d.window).unwrap_or(0);
                    format!(
                        "{session} is wandering on {door}: its last turn ended `{fail}` with no \
                         progress. {} Never killed: that is the operator's call",
                        bigger(snap, &h.request, placed.host.as_deref(), window)
                    )
                }
                _ => continue,
            };
            out.push(Event::Told {
                hold: h.id.clone(),
                requester: h.holder.clone(),
                line,
            });
        }

        let mut pools: BTreeMap<String, bool> = BTreeMap::new();
        for d in snap.doors.iter().filter(|d| !d.metered && d.cap.is_some()) {
            *pools.entry(d.pool.clone()).or_default() |= d.taken.is_some();
        }
        for (pool, up) in &pools {
            let was = self.pools.insert(pool.clone(), *up);
            let on = bound.iter().filter(|b| b.1.pool == *pool);
            match (was, *up) {
                (Some(true), false) => {
                    for (h, placed, session) in on {
                        out.push(Event::Told {
                            hold: h.id.clone(),
                            requester: h.holder.clone(),
                            line: format!(
                                "{session}: {} stopped answering. Between turns it moves to {}; \
                                 a turn under way fails over as it always did",
                                placed.door,
                                fallback(snap, &placed.door)
                            ),
                        });
                    }
                }
                (Some(false), true) => {
                    for (h, placed, session) in on {
                        out.push(Event::Told {
                            hold: h.id.clone(),
                            requester: h.holder.clone(),
                            line: format!("{session}: {} answers again", placed.door),
                        });
                    }
                }
                _ => {}
            }
        }

        for host in &snap.hosts {
            let up = match &host.probe {
                Probe::Ok => true,
                Probe::Failed(_) => false,
                Probe::NotAsked => continue,
            };
            let was = self.hosts.insert(host.name.to_ascii_lowercase(), up);
            if up || was != Some(true) {
                continue;
            }
            let why = match &host.probe {
                Probe::Failed(w) => w.clone(),
                _ => String::new(),
            };
            let on: Vec<_> = bound
                .iter()
                .filter(|b| {
                    b.1.host
                        .as_deref()
                        .is_some_and(|x| x.eq_ignore_ascii_case(&host.name))
                })
                .collect();
            for (h, _, session) in &on {
                out.push(Event::Told {
                    hold: h.id.clone(),
                    requester: h.holder.clone(),
                    line: format!(
                        "{session}: host {} stopped answering its probe ({why}). Its tools run \
                         there and uncommitted edits live only there, so nothing was moved: wait \
                         for it, or commit when it is back and move",
                        host.name
                    ),
                });
            }
            if !on.is_empty() {
                out.push(Event::Told {
                    hold: String::new(),
                    requester: OPERATOR.into(),
                    line: format!(
                        "placement: host {} is down ({why}) with {} placed session(s) whose \
                         uncommitted work is there",
                        host.name,
                        on.len()
                    ),
                });
            }
        }
        out
    }
}

/// The bigger-window door with a free seat, as a proposal, or why there is none.
fn bigger(snap: &Snapshot, req: &Request, host: Option<&str>, window: u64) -> String {
    let mut want = req.clone();
    want.sticky = None;
    want.needs.window = Some(window + 1);
    if let Some(h) = host {
        want.needs.host.only = vec![h.to_string()];
    }
    match decide(snap, &want) {
        Decision::Placed(p) => format!(
            "{} has a {}k window and a free seat: `placement.move` with needs.window {} proposes \
             it (a re-prefill on the new door)",
            p.door,
            snap.door(&p.door).and_then(|d| d.window).unwrap_or(0) / 1024,
            window + 1
        ),
        Decision::Wait { why, .. } | Decision::Refused { why, .. } => {
            format!("No bigger door now: {why}")
        }
        Decision::Pinned => String::new(),
    }
}

/// The `[fallback]` door after `door`, with its seats.
fn fallback(snap: &Snapshot, door: &str) -> String {
    match snap
        .fallback
        .iter()
        .find(|f| !f.eq_ignore_ascii_case(door))
        .and_then(|f| snap.door(f))
    {
        Some(d) => {
            let s = snap.seats(&d.pool);
            match s.free() {
                Some(0) => format!("{} (full now, so it waits)", d.name),
                Some(n) => format!("{} ({n} free)", d.name),
                None => d.name.clone(),
            }
        }
        None => "no `[fallback]` door, so it waits for this one".into(),
    }
}

#[cfg(test)]
mod tests;
