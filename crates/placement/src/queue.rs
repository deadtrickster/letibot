//! The start queue: one queue, interactive before batch, no head-of-line blocking, round robin
//! among requesters when a seat frees, and every reservation a visible hold. Pure: the service
//! hands in the snapshot and the clock.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ladder::{Decision, Placed, Request, decide, fitting_pools};
use crate::needs::{DEFAULT_BOUND_MS, Priority};
use crate::snapshot::Snapshot;

/// A hold not bound to a session, or a queued start nobody waits on, lapses after this.
pub const LEASE_GRACE_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    Seat,
    Host,
    Build,
    Port,
}

/// Where a hold stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HoldState {
    /// Waiting for a seat; `why` is the last reason it did not fit.
    Queued { why: String, overdue: bool },
    /// Placed; `session` once the start ran.
    Placed {
        placed: Box<Placed>,
        session: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    pub id: String,
    pub kind: HoldKind,
    /// The door's pool for a seat, the host for a build.
    pub resource: String,
    pub holder: String,
    pub since_ms: u64,
    /// The queue's bound for a queued start; the grace for an unbound placed one.
    pub expires_ms: Option<u64>,
    pub why: String,
    pub request: Request,
    /// Last time the requester asked after it: a queued start nobody waits on lapses.
    pub seen_ms: u64,
    pub state: HoldState,
}

impl Hold {
    pub fn is_queued(&self) -> bool {
        matches!(self.state, HoldState::Queued { .. })
    }
}

/// What an offer came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Offer {
    Placed {
        hold: String,
        placed: Box<Placed>,
    },
    Queued {
        hold: String,
        position: usize,
        why: String,
    },
    Refused {
        why: String,
    },
    Pinned,
}

/// What a wake or a sweep did, for the service to tell the requester.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Granted {
        hold: String,
        requester: String,
    },
    Refused {
        hold: String,
        requester: String,
        why: String,
    },
    Overdue {
        hold: String,
        requester: String,
        why: String,
    },
    Lapsed {
        hold: String,
        requester: String,
        why: String,
    },
    /// A line for a placed session's requester: a wall, a stall, a door or host gone.
    Told {
        hold: String,
        requester: String,
        line: String,
    },
}

#[derive(Debug, Default)]
pub struct Queue {
    next: u64,
    holds: BTreeMap<String, Hold>,
    /// Arrival order of queued holds.
    order: Vec<String>,
    /// The requester last granted, so the next grant goes round.
    last: Option<String>,
    /// Why a hold ended, kept so a late `wait` is told.
    ended: BTreeMap<String, String>,
}

impl Queue {
    pub fn new() -> Queue {
        Queue::default()
    }

    pub fn hold(&self, id: &str) -> Option<&Hold> {
        self.holds.get(id)
    }

    pub fn holds(&self) -> impl Iterator<Item = &Hold> {
        self.holds.values()
    }

    pub fn ended(&self, id: &str) -> Option<&str> {
        self.ended.get(id).map(String::as_str)
    }

    pub fn queued(&self) -> usize {
        self.order.len()
    }

    /// The snapshot with this queue's holds and waiters folded in, for one requester's decision.
    pub fn fold(&self, snap: Snapshot) -> Snapshot {
        self.fold_for(snap, None)
    }

    /// As [`Queue::fold`], leaving out the hold of the session `moving`, which a move gives back.
    pub fn fold_for(&self, mut snap: Snapshot, moving: Option<&str>) -> Snapshot {
        snap.held.clear();
        snap.waiters.clear();
        for h in self.holds.values() {
            if let (
                Some(m),
                HoldState::Placed {
                    session: Some(s), ..
                },
            ) = (moving, &h.state)
                && s == m
            {
                continue;
            }
            match &h.state {
                HoldState::Placed { placed, .. } => snap
                    .held
                    .entry(placed.pool.clone())
                    .or_default()
                    .push(h.holder.clone()),
                HoldState::Queued { .. } => {
                    for pool in fitting_pools(&snap, &h.request) {
                        snap.waiters
                            .entry(pool)
                            .or_default()
                            .insert(h.holder.clone());
                    }
                }
            }
        }
        snap
    }

    /// A new start. Queued starts are tried first, so a newcomer never takes a seat a waiter fits.
    pub fn offer(&mut self, snap: &Snapshot, req: Request, now: u64) -> (Offer, Vec<Event>) {
        let events = self.wake(snap, now);
        let folded = self.fold_for(snap.clone(), req.moving.as_deref());
        let offer = match decide(&folded, &req) {
            Decision::Pinned => Offer::Pinned,
            Decision::Refused { why, .. } => Offer::Refused { why },
            Decision::Placed(p) => {
                let id = self.mint();
                self.insert_placed(&id, req, p.clone(), now);
                Offer::Placed {
                    hold: id,
                    placed: Box::new(p),
                }
            }
            Decision::Wait { why, .. } => {
                let id = self.mint();
                let bound = req.needs.by_ms.unwrap_or(now + DEFAULT_BOUND_MS);
                self.holds.insert(
                    id.clone(),
                    Hold {
                        id: id.clone(),
                        kind: HoldKind::Seat,
                        resource: String::new(),
                        holder: req.requester.clone(),
                        since_ms: now,
                        expires_ms: Some(bound),
                        why: why.clone(),
                        request: req,
                        seen_ms: now,
                        state: HoldState::Queued {
                            why: why.clone(),
                            overdue: false,
                        },
                    },
                );
                self.order.push(id.clone());
                let position = self.position(&id).unwrap_or(0);
                Offer::Queued {
                    hold: id,
                    position,
                    why,
                }
            }
        };
        (offer, events)
    }

    /// 1-based place in line: interactive before batch, then arrival.
    pub fn position(&self, id: &str) -> Option<usize> {
        self.line().iter().position(|h| h == id).map(|i| i + 1)
    }

    fn line(&self) -> Vec<String> {
        let mut line: Vec<(Priority, usize, String)> = self
            .order
            .iter()
            .enumerate()
            .filter_map(|(i, id)| {
                let h = self.holds.get(id)?;
                Some((h.request.needs.priority, i, id.clone()))
            })
            .collect();
        line.sort();
        line.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Try the queued starts against `snap`: each grant restarts the round after its requester,
    /// so two requesters waiting on one door take turns.
    pub fn wake(&mut self, snap: &Snapshot, now: u64) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let line = self.line();
            if line.is_empty() {
                break;
            }
            // Requesters in the order their best start stands, rotated past the last one granted.
            let mut requesters: Vec<(Priority, String)> = Vec::new();
            for id in &line {
                let h = &self.holds[id];
                if !requesters.iter().any(|(_, r)| *r == h.holder) {
                    requesters.push((h.request.needs.priority, h.holder.clone()));
                }
            }
            let top = requesters[0].0;
            let mut ring: Vec<String> = requesters
                .iter()
                .filter(|(p, _)| *p == top)
                .map(|(_, r)| r.clone())
                .collect();
            let rest: Vec<String> = requesters
                .iter()
                .filter(|(p, _)| *p != top)
                .map(|(_, r)| r.clone())
                .collect();
            if let Some(last) = &self.last
                && let Some(i) = ring.iter().position(|r| r == last)
            {
                ring.rotate_left(i + 1);
            }
            ring.extend(rest);
            let mut granted = false;
            'requesters: for r in ring {
                let mine: Vec<String> = line
                    .iter()
                    .filter(|id| self.holds[*id].holder == r)
                    .cloned()
                    .collect();
                for id in mine {
                    let req = self.holds[&id].request.clone();
                    let folded = self.fold_for(snap.clone(), req.moving.as_deref());
                    match decide(&folded, &req) {
                        Decision::Placed(p) => {
                            self.order.retain(|x| *x != id);
                            self.holds.remove(&id);
                            self.insert_placed(&id, req, p, now);
                            self.last = Some(r.clone());
                            events.push(Event::Granted {
                                hold: id,
                                requester: r.clone(),
                            });
                            granted = true;
                            break 'requesters;
                        }
                        Decision::Wait { why, .. } => {
                            if let Some(h) = self.holds.get_mut(&id)
                                && let HoldState::Queued { why: w, .. } = &mut h.state
                            {
                                *w = why;
                            }
                        }
                        Decision::Refused { why, .. } => {
                            self.end(&id, format!("refused: {why}"));
                            events.push(Event::Refused {
                                hold: id,
                                requester: r.clone(),
                                why,
                            });
                        }
                        Decision::Pinned => {}
                    }
                }
            }
            if !granted {
                break;
            }
        }
        events
    }

    /// The hold `session` is bound to, if any.
    pub fn bound_to(&self, session: &str) -> Option<&Hold> {
        self.holds.values().find(
            |h| matches!(&h.state, HoldState::Placed { session: Some(s), .. } if s == session),
        )
    }

    /// Swap an unbound placed hold onto another placement among its candidates.
    pub fn repick(&mut self, id: &str, p: Placed) -> bool {
        match self.holds.get_mut(id) {
            Some(Hold {
                state:
                    HoldState::Placed {
                        placed,
                        session: None,
                    },
                why,
                resource,
                kind,
                ..
            }) => {
                (*kind, *resource) = match (&p.cargo_jobs, &p.host) {
                    (Some(_), Some(h)) => (HoldKind::Build, h.clone()),
                    _ => (HoldKind::Seat, p.pool.clone()),
                };
                *why = p.why.clone();
                **placed = p;
                true
            }
            _ => false,
        }
    }

    /// A session the service placed before it restarted, still open: hold its seat again.
    pub fn adopt(&mut self, req: Request, p: Placed, session: &str, now: u64) -> String {
        let id = self.mint();
        self.insert_placed(&id, req, p, now);
        self.bind(&id, session);
        id
    }

    /// The start ran as `session`: the hold lives until that session closes. A session holds one
    /// seat, so a hold it was bound to before (a move) is released.
    pub fn bind(&mut self, id: &str, session: &str) -> bool {
        if !matches!(
            self.holds.get(id),
            Some(Hold {
                state: HoldState::Placed { .. },
                ..
            })
        ) {
            return false;
        }
        let before: Vec<String> = self
            .holds
            .values()
            .filter(|h| {
                h.id != id
                    && matches!(&h.state, HoldState::Placed { session: Some(s), .. } if s == session)
            })
            .map(|h| h.id.clone())
            .collect();
        for old in before {
            self.end(&old, format!("its session moved to {id}"));
        }
        match self.holds.get_mut(id) {
            Some(Hold {
                state: HoldState::Placed { session: s, .. },
                expires_ms,
                ..
            }) => {
                *s = Some(session.to_string());
                *expires_ms = None;
                true
            }
            _ => false,
        }
    }

    pub fn touch(&mut self, id: &str, now: u64) {
        if let Some(h) = self.holds.get_mut(id) {
            h.seen_ms = now;
            if let HoldState::Placed { session: None, .. } = h.state {
                h.expires_ms = Some(now + LEASE_GRACE_MS);
            }
        }
    }

    pub fn cancel(&mut self, id: &str) -> bool {
        let found = self.holds.contains_key(id);
        if found {
            self.end(id, "cancelled by its requester".into());
        }
        found
    }

    /// Every bound session, for the service to ask which are still open.
    pub fn sessions(&self) -> Vec<String> {
        self.holds
            .values()
            .filter_map(|h| match &h.state {
                HoldState::Placed { session, .. } => session.clone(),
                _ => None,
            })
            .collect()
    }

    /// Release the holds of sessions no longer open. Answers how many were released.
    pub fn close_sessions(&mut self, live: &BTreeSet<String>) -> usize {
        let gone: Vec<String> = self
            .holds
            .values()
            .filter(|h| {
                matches!(&h.state, HoldState::Placed { session: Some(s), .. } if !live.contains(s))
            })
            .map(|h| h.id.clone())
            .collect();
        for id in &gone {
            self.end(id, "its session closed".into());
        }
        gone.len()
    }

    /// Release the hold bound to `session`.
    pub fn closed(&mut self, session: &str) -> bool {
        let ids: Vec<String> = self
            .holds
            .values()
            .filter(
                |h| matches!(&h.state, HoldState::Placed { session: Some(s), .. } if s == session),
            )
            .map(|h| h.id.clone())
            .collect();
        for id in &ids {
            self.end(id, "its session closed".into());
        }
        !ids.is_empty()
    }

    /// Lapse what nobody holds any more, and tell a queued start once that it passed its bound.
    pub fn sweep(&mut self, now: u64) -> Vec<Event> {
        let mut events = Vec::new();
        let ids: Vec<String> = self.holds.keys().cloned().collect();
        for id in ids {
            let h = &self.holds[&id];
            let requester = h.holder.clone();
            match &h.state {
                HoldState::Placed { session: None, .. } => {
                    if h.expires_ms.is_some_and(|e| now >= e) {
                        let why = "placed and never started within the grace".to_string();
                        self.end(&id, why.clone());
                        events.push(Event::Lapsed {
                            hold: id,
                            requester,
                            why,
                        });
                    }
                }
                HoldState::Placed { .. } => {}
                HoldState::Queued { why, overdue } => {
                    if now.saturating_sub(h.seen_ms) >= LEASE_GRACE_MS {
                        let why = "nobody waited on it within the grace".to_string();
                        self.end(&id, why.clone());
                        events.push(Event::Lapsed {
                            hold: id,
                            requester,
                            why,
                        });
                    } else if !overdue && h.expires_ms.is_some_and(|e| now >= e) {
                        let why = format!("past its bound and still queued: {why}");
                        if let Some(Hold {
                            state: HoldState::Queued { overdue, .. },
                            ..
                        }) = self.holds.get_mut(&id)
                        {
                            *overdue = true;
                        }
                        events.push(Event::Overdue {
                            hold: id,
                            requester,
                            why,
                        });
                    }
                }
            }
        }
        events
    }

    fn mint(&mut self) -> String {
        self.next += 1;
        format!("p-{}", self.next)
    }

    fn insert_placed(&mut self, id: &str, req: Request, p: Placed, now: u64) {
        let (kind, resource) = match (&p.cargo_jobs, &p.host) {
            (Some(_), Some(h)) => (HoldKind::Build, h.clone()),
            _ => (HoldKind::Seat, p.pool.clone()),
        };
        self.holds.insert(
            id.to_string(),
            Hold {
                id: id.to_string(),
                kind,
                resource,
                holder: req.requester.clone(),
                since_ms: now,
                expires_ms: Some(now + LEASE_GRACE_MS),
                why: p.why.clone(),
                request: req,
                seen_ms: now,
                state: HoldState::Placed {
                    placed: Box::new(p),
                    session: None,
                },
            },
        );
    }

    fn end(&mut self, id: &str, why: String) {
        self.holds.remove(id);
        self.order.retain(|x| x != id);
        self.ended.insert(id.to_string(), why);
        // Bounded: the reasons are for a late `wait`, not a history.
        while self.ended.len() > 1024 {
            let first = self.ended.keys().next().cloned();
            if let Some(k) = first {
                self.ended.remove(&k);
            }
        }
    }
}
