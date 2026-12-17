//! The operator's verbs on the two queues - `/queue
//! approve|restart|veto|rm|reset|clean|regate`.

use std::path::Path;

use letibot_sessionlog::SessionEvent;

use crate::slash::QueueScope;
use letibot_tokencore::store::{
    Approval, HealthState, LiveGate, MergeRow, MergeState, Move, ReviewKind, ReviewRow,
    ReviewState, Store, TargetHealth,
};

use super::gate::now_ms;
use super::git;
use super::waits::{self, Waiting};

/// A row either queue holds, found by its id or a unique prefix of it.
enum Found {
    Review(ReviewRow),
    Merge(MergeRow),
}

fn find(store: &Store, id: &str) -> Result<Found, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("name a row: `/queue VERB ID` (the id the queue pane shows)".into());
    }
    let reviews = store.review_rows(None).map_err(|e| e.to_string())?;
    let merges = store.merge_rows(None).map_err(|e| e.to_string())?;
    if let Some(r) = reviews.iter().find(|r| r.id == id) {
        return Ok(Found::Review(r.clone()));
    }
    if let Some(m) = merges.iter().find(|m| m.id == id) {
        return Ok(Found::Merge(m.clone()));
    }
    let mut hits: Vec<Found> = reviews
        .into_iter()
        .filter(|r| r.id.starts_with(id))
        .map(Found::Review)
        .chain(
            merges
                .into_iter()
                .filter(|m| m.id.starts_with(id))
                .map(Found::Merge),
        )
        .collect();
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => Err(format!("no row of either queue is called `{id}`")),
        n => Err(format!("`{id}` names {n} rows; give more of the id")),
    }
}

/// The repository a `/queue` verb typed in a session at `workspace` may act in: `None` is every
/// repository. [`QueueScope::Here`] is the session's own (the queues' key for its workspace), and a
/// session of no repository is told so with the lines that reach one.
pub fn scope_repository(workspace: &Path, scope: &QueueScope) -> Result<Option<String>, String> {
    match scope {
        QueueScope::All => Ok(None),
        QueueScope::Repo(p) => git::repository_key(Path::new(p))
            .map(Some)
            .ok_or_else(|| format!("{p} is not a git repository")),
        QueueScope::Here => super::repository_of_workspace(workspace)
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "this session's workspace {} is in no repository, so it has no queue of its \
                     own; `/queue all VERB …` acts across every repository, and `/queue /REPO \
                     VERB …` in one",
                    workspace.display()
                )
            }),
    }
}

/// Every repository a `/queue` verb may act in - [`scope_repository`] for several: `[None]`
/// is every repository, a session of one repository is `[Some(it)]`, and a session of a
/// folder that is one project of several (`git::repos_of_workspace`) is each of them.
pub fn scope_repositories(
    workspace: &Path,
    scope: &QueueScope,
) -> Result<Vec<Option<String>>, String> {
    match scope {
        QueueScope::Here => {
            let many = super::repositories_of_workspace(workspace);
            if many.len() > 1 {
                return Ok(many.into_iter().map(Some).collect());
            }
            scope_repository(workspace, scope).map(|r| vec![r])
        }
        _ => scope_repository(workspace, scope).map(|r| vec![r]),
    }
}

/// The repository the row `id` is a row of - for a verb in a session of several to act in the
/// right one. `None` for a row no queue holds, which the verb itself refuses by name.
pub fn row_repository(store: &Store, id: &str) -> Option<String> {
    match find(store, id).ok()? {
        Found::Review(r) => Some(r.repository),
        Found::Merge(m) => Some(m.repository),
    }
}

/// Whether the row `id` names is in `repository` (`None` is every repository). A row of another
/// repository is refused with the line that acts on it, so a verb typed in one project's session
/// never moves another project's row by accident.
pub fn in_scope(store: &Store, id: &str, repository: Option<&str>) -> Result<(), String> {
    let Some(here) = repository else {
        return Ok(());
    };
    let (its, verb_id) = match find(store, id)? {
        Found::Review(r) => (r.repository, r.id),
        Found::Merge(m) => (m.repository, m.id),
    };
    if its == here {
        return Ok(());
    }
    Err(format!(
        "`{verb_id}` is a row of {its}, not of this session's repository {here}; `/queue all \
         VERB {verb_id}` (or `/queue {its} VERB {verb_id}`) acts on it"
    ))
}

fn announce(events: &dyn Fn(SessionEvent), queue: &str, id: &str, to: &str, why: &str) {
    events(SessionEvent::QueueMoved {
        queue: queue.into(),
        id: id.into(),
        to: to.into(),
        why: why.into(),
    });
}

fn by(session: &str) -> String {
    format!("operator:{session}")
}

/// Write down the waiter a verb's actor is, when the actor is a session: the gate's verdict is
/// delivered to it, so asking for a gate and polling for its answer are not the same act.
fn watch(store: &Store, repository: &str, what: &Waiting, who: &str) {
    let Some(session) = waits::session_of(who) else {
        return;
    };
    if let Err(e) = waits::watch(store, repository, what, session) {
        eprintln!("  merge queue: the wait `{who}` asked for could not be written: {e}");
    }
}

/// The mover's kind, `operator` for `operator:<session>` and `bridge` for `bridge:<handle>`.
fn actor(who: &str) -> &str {
    who.split(':').next().unwrap_or("operator")
}

/// A verb the table rules on. The others only take rows out of line, which any mover may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Approve,
    Restart,
    /// Kill the gate of a row: the row's own, not somebody else's, and the operator's any.
    Stop,
}

/// What the table reads about a row: who wrote it, who put it where it is, and whether it is out.
pub(crate) struct Facts<'a> {
    /// The session that enqueued it: `bridge:<handle>` for the bridge, a session id for an agent.
    pub author: &'a str,
    /// Who moved it into its current state, from its last transition.
    pub parked_by: &'a str,
    pub withdrawn: bool,
}

/// The one verb x actor x state rule. The operator may do anything; a bridge may not approve
/// what a bridge enqueued; an agent may restart its own rows and the queue's own (a red main's
/// review has no author, and the project's session is who acts on it); nobody but the operator undoes
/// the operator's park or any withdrawal.
pub(crate) fn may(verb: Verb, who: &str, row: &Facts) -> Result<(), String> {
    let (kind, name) = who.split_once(':').unwrap_or((who, ""));
    if kind == "operator" {
        return Ok(());
    }
    match verb {
        Verb::Approve if kind == "bridge" && row.author.starts_with("bridge:") => Err(format!(
            "a row the bridge enqueued (`{}`) is approved by the operator, not by `{who}`: \
             `/queue approve ID` in a session",
            row.author
        )),
        Verb::Approve if kind == "bridge" => Ok(()),
        Verb::Approve => Err(format!(
            "only the operator approves over a reviewer, not `{who}`"
        )),
        Verb::Restart if row.parked_by.starts_with("operator:") => Err(format!(
            "the operator parked it (`{}`), so only the operator restarts it",
            row.parked_by
        )),
        Verb::Restart if row.withdrawn => Err(format!(
            "a withdrawn row is restarted by the operator, not by `{who}`"
        )),
        Verb::Restart if kind == "agent" && !row.author.is_empty() && row.author != name => {
            Err(format!(
                "`{who}` may restart only its own rows; this one is `{}`'s",
                row.author
            ))
        }
        Verb::Restart => Ok(()),
        // A stop is the model's answer to a gate that is going nowhere, and it is its OWN gate's:
        // an agent or a bridge stops the gate of a row it enqueued, or one its own `regate` started.
        Verb::Stop if row.author != name && row.author != who => Err(format!(
            "`{who}` may stop only the gate of its own row; this one is `{}`'s",
            row.author
        )),
        Verb::Stop => Ok(()),
    }
}

/// The last mover of a row into `state`, from its history.
fn parked_by(store: &Store, queue: &str, id: &str, state: &str) -> String {
    store
        .transitions(queue, id)
        .ok()
        .and_then(|t| t.into_iter().rev().find(|t| t.to_state == state))
        .map(|t| t.by)
        .unwrap_or_default()
}

/// Approve over the reviewer: a review row that is waiting, under review, rejected, undecided or
/// blocked becomes `approved` at the head its branch has NOW, and a merge row is born for it; the
/// merge gate still runs.
pub fn approve(
    store: &Store,
    id: &str,
    session: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    approve_by(store, id, &by(session), events)
}

/// [`approve`], with the mover named whole (`bridge:<handle>` for the Claude Code bridge).
pub fn approve_by(
    store: &Store,
    id: &str,
    who: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let Found::Review(r) = find(store, id)? else {
        return Err(format!(
            "`{id}` is a merge row: it is approved already. `/queue restart {id}` puts a parked \
             landing back in line."
        ));
    };
    if r.kind == ReviewKind::Target {
        return Err(format!(
            "`{}` is the review of the RED target `{}`, not a branch: there is nothing to land. It \
             ends when the target is green again.",
            r.id, r.target
        ));
    }
    if !matches!(
        r.state,
        ReviewState::Waiting
            | ReviewState::Reviewing
            | ReviewState::Rejected
            | ReviewState::CannotDecide
            | ReviewState::Blocked
    ) {
        return Err(format!(
            "`{}` is `{}`; only a waiting, reviewing, rejected, undecided or blocked review can be \
             approved",
            r.id,
            r.state.as_str()
        ));
    }
    may(
        Verb::Approve,
        who,
        &Facts {
            author: &r.session_id,
            parked_by: "",
            withdrawn: false,
        },
    )?;
    let head = git::branch_head(Path::new(&r.repository), &r.branch).ok_or_else(|| {
        format!(
            "`{}` cannot be read in {}, so there is no head to approve",
            r.branch, r.repository
        )
    })?;
    let actor = actor(who);
    let why = format!(
        "approved by the {actor} over the reviewer at {head} (was `{}`); the merge gate still runs",
        r.state.as_str()
    );
    let merge_id = format!("m-{}-{}", r.id, now_ms());
    let ok = store
        .approve_review(
            &r.id,
            &Approval {
                expect: r.state,
                expect_owner: None,
                reviewed_sha: head.clone(),
                // The operator approved the diff the ROW named; the queue never handed them a
                // merge base of their own, so there is no base to record beside this verdict.
                reviewed_base: String::new(),
                by: who.to_string(),
                reasons: vec![format!("approved by the {actor} (decision 5)")],
                files: vec![],
                commands: vec![],
                why: why.clone(),
                merge_id: merge_id.clone(),
            },
            now_ms(),
        )
        .map_err(|e| e.to_string())?;
    if !ok {
        return Err(format!("`{}` moved while you asked; look again", r.id));
    }
    announce(events, "review", &r.id, "approved", &why);
    announce(events, "merge", &merge_id, "queued", &why);
    Ok(format!(
        "`{}` approved at {head}; it is in the merge queue as `{merge_id}` and lands when its gate \
         passes",
        r.branch
    ))
}

/// Try again - a parked review back to `waiting`, a parked landing back to `queued`.
pub fn restart(
    store: &Store,
    id: &str,
    session: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    restart_by(store, id, &by(session), events)
}

/// [`restart`], with the mover named whole - `agent:<session>` for the `queue` tool, so the history
/// says a model did it and not the operator.
pub fn restart_by(
    store: &Store,
    id: &str,
    who: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let who = who.to_string();
    let actor = actor(&who).to_string();
    match find(store, id)? {
        Found::Review(r) => {
            // A `waiting` row held back by a MODEL LIMIT, and only that one: the provider's window
            // may have been lifted by hand or the plan changed, which is a fact about now and not
            // about the pass. The box's own waits - a VM slot, a reviewer host's room, a tree that
            // could not be made - are not a person's to overrule, and the next pass would park the
            // row again for the same reason.
            let held = r.state == ReviewState::Waiting
                && super::model_limit::is_a_limit_wait(&r)
                && super::capacity::held_until(&r.failure, r.deadline_ms, now_ms());
            if !held
                && r.state == ReviewState::Waiting
                && super::capacity::held_until(&r.failure, r.deadline_ms, now_ms())
            {
                return Err(format!(
                    "`{}` waits for the box, not for a reviewer ({}): that hold is the box's own \
                     and comes off when it can, so restarting now would only spend the wait",
                    r.id,
                    super::capacity::gist(&r.failure)
                ));
            }
            if !held && r.state == ReviewState::Approved {
                // Which door takes it depends on where the approval is: an `rm` of the review row
                // refuses while a landing holds the branch, so naming it blindly sent the person
                // into a second refusal.
                let merges = store
                    .merge_rows(Some(&r.repository))
                    .map_err(|e| e.to_string())?;
                return Err(match super::landing_in_line(&merges, &r.id) {
                    Some(m) => format!(
                        "`{}` is `approved`, not parked, and `{}` is landing it ({}): that is the \
                         row to move - `rm {}` takes the landing out of line",
                        r.id,
                        m.id,
                        m.state.as_str(),
                        m.id
                    ),
                    None => format!(
                        "`{}` is `approved`, not parked: `rm {}` takes it out of the queue and \
                         leaves the branch where it is",
                        r.id, r.id
                    ),
                });
            }
            if !held
                && !matches!(
                    r.state,
                    ReviewState::Rejected
                        | ReviewState::CannotDecide
                        | ReviewState::Blocked
                        | ReviewState::Withdrawn
                )
            {
                return Err(format!("`{}` is `{}`, not parked", r.id, r.state.as_str()));
            }
            may(
                Verb::Restart,
                &who,
                &Facts {
                    author: &r.session_id,
                    parked_by: &parked_by(store, "review", &r.id, r.state.as_str()),
                    withdrawn: r.state == ReviewState::Withdrawn,
                },
            )?;
            let why = format!("restarted by the {actor} (was `{}`)", r.state.as_str());
            let ok = store
                .move_review(
                    &r.id,
                    r.state,
                    ReviewState::Waiting,
                    &Move::new(&who, why.clone())
                        .set("attempts", 0u32)
                        .set("failure", "")
                        .set("owner", "")
                        .clear("reviewer")
                        .clear("deadline_ms")
                        .clear("verdict")
                        .clear("verdict_by")
                        .clear("reviewed_sha")
                        // A restarted row waits for a reviewer again, so it names no base it did
                        // not judge - the four clears are one state (R537).
                        .clear("reviewed_base"),
                    now_ms(),
                )
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err(format!("`{}` moved while you asked; look again", r.id));
            }
            announce(events, "review", &r.id, "waiting", &why);
            watch(store, &r.repository, &Waiting::Row(r.id.clone()), &who);
            Ok(format!("`{}` waits for a reviewer again", r.branch))
        }
        Found::Merge(m) => {
            if !matches!(
                m.state,
                MergeState::Failed
                    | MergeState::TimedOut
                    | MergeState::Conflict
                    | MergeState::Blocked
                    | MergeState::Withdrawn
            ) {
                return Err(format!("`{}` is `{}`, not parked", m.id, m.state.as_str()));
            }
            let author = store
                .review_row(&m.review_id)
                .ok()
                .flatten()
                .map(|r| r.session_id)
                .unwrap_or_default();
            may(
                Verb::Restart,
                &who,
                &Facts {
                    author: &author,
                    parked_by: &parked_by(store, "merge", &m.id, m.state.as_str()),
                    withdrawn: m.state == MergeState::Withdrawn,
                },
            )?;
            let why = format!("restarted by the {actor} (was `{}`)", m.state.as_str());
            let ok = store
                .move_merge(
                    &m.id,
                    m.state,
                    MergeState::Queued,
                    &Move::new(&who, why.clone()).set("owner", ""),
                    now_ms(),
                )
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err(format!("`{}` moved while you asked; look again", m.id));
            }
            announce(events, "merge", &m.id, "queued", &why);
            watch(
                store,
                &m.repository,
                &Waiting::Row(m.review_id.clone()),
                &who,
            );
            Ok(format!("`{}` is back in line to land", m.branch))
        }
    }
}

/// The operator's rejection - a review rejected in the person's words (the complaints go back with
/// the next restart's message); a landing withdrawn.
pub fn veto(
    store: &Store,
    id: &str,
    why: &str,
    session: &str,
    deliver: &dyn Fn(&str, &str) -> Result<String, String>,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    veto_by(store, id, why, &by(session), deliver, events)
}

/// [`veto`], with the mover named whole.
pub fn veto_by(
    store: &Store,
    id: &str,
    why: &str,
    who: &str,
    deliver: &dyn Fn(&str, &str) -> Result<String, String>,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let actor = actor(who);
    let words = if why.trim().is_empty() {
        "no reason given".to_string()
    } else {
        why.trim().to_string()
    };
    match find(store, id)? {
        Found::Review(r) => {
            if !r.state.is_open() {
                return Err(format!("`{}` is `{}`, not open", r.id, r.state.as_str()));
            }
            let said = format!("vetoed by the {actor}: {words}");
            let ok = store
                .move_review(
                    &r.id,
                    r.state,
                    ReviewState::Rejected,
                    &Move::new(who, said.clone())
                        .set("owner", "")
                        .set("verdict", "reject")
                        .set("verdict_by", who.to_string())
                        .set("reviewed_sha", r.head_sha.clone())
                        .set(
                            "reasons_json",
                            serde_json::to_string(&vec![words.clone()]).unwrap_or_default(),
                        ),
                    now_ms(),
                )
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err(format!("`{}` moved while you asked; look again", r.id));
            }
            announce(events, "review", &r.id, "rejected", &said);
            let told = deliver(&r.session_id, &super::notices::vetoed(&r, &words));
            Ok(match told {
                Ok(_) => format!("`{}` vetoed; the child that wrote it was told", r.branch),
                Err(e) => format!("`{}` vetoed; the child could not be told: {e}", r.branch),
            })
        }
        Found::Merge(m) => {
            // A running gate is taken out by `rm`, not by `veto` - `veto` is *rejected in your words
            // sent back to the child*, and a landing has no child left to send it to.
            if m.state == MergeState::Gating {
                return Err(format!(
                    "`{}` is `gating`; `/queue rm {}` takes it out of line while its gate runs",
                    m.id, m.id
                ));
            }
            withdraw_merge(
                store,
                &m,
                &format!("vetoed by the {actor}: {words}"),
                who,
                events,
            )
        }
    }
}

fn withdraw_merge(
    store: &Store,
    m: &MergeRow,
    why: &str,
    who: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    // `gating` is withdrawable too: *take it out of line* is the person's answer to a gate
    // that is going nowhere, and refusing it left the pane no way out of the one state a queue
    // gets stuck in. `landed_local` too: its commit is on the target here and the push failed, so
    // `rm` is the way to say "I am done with this row" while the queue watches origin.
    if !matches!(
        m.state,
        MergeState::Queued
            | MergeState::Gating
            | MergeState::Blocked
            | MergeState::Failed
            | MergeState::TimedOut
            | MergeState::Conflict
            | MergeState::LandedLocal
    ) {
        return Err(format!(
            "`{}` is `{}` and cannot be withdrawn",
            m.id,
            m.state.as_str()
        ));
    }
    let ok = store
        .move_merge(
            &m.id,
            m.state,
            MergeState::Withdrawn,
            &Move::new(who, why),
            now_ms(),
        )
        .map_err(|e| e.to_string())?;
    if !ok {
        return Err(format!("`{}` moved while you asked; look again", m.id));
    }
    announce(events, "merge", &m.id, "withdrawn", why);
    // A row out of line has no gate: one still running for it would hold the box's build lock and
    // judge a branch nobody waits for. The verdict it then writes is `stopped`, and a row that has
    // left `gating` is not moved by it.
    let stopped = stop_gate_of(store, &m.repository, &[&m.id], who, why, events)?;
    Ok(format!(
        "`{}` withdrawn from the merge queue; the branch stays{stopped}",
        m.branch
    ))
}

/// Take down the gate of `ids`, if that is the one running - answered with the clause a caller adds to
/// its own sentence, empty when no gate of those rows was running.
fn stop_gate_of(
    store: &Store,
    repository: &str,
    ids: &[&str],
    who: &str,
    why: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let Some(gate) = store.live_gate(repository).map_err(|e| e.to_string())? else {
        return Ok(String::new());
    };
    let carries_one = gate.entries().iter().any(|e| ids.contains(e));
    if !carries_one || gate.stopping() {
        return Ok(String::new());
    }
    // `false` is a gate that ended between the read and the ask: it judged nothing about this row,
    // which is out of line either way.
    let _ = store
        .ask_gate_stop(repository, &gate.run_id, who, why)
        .map_err(|e| e.to_string())?;
    announce(
        events,
        "gate",
        &gate.run_id,
        "stopping",
        &format!("{} by {who}: {why}", super::serve::STOPPED),
    );
    Ok("; the gate it was under is stopped too".to_string())
}

/// Take a row out - withdrawn, with the person's words; the branch and its worktree stay.
pub fn remove(
    store: &Store,
    id: &str,
    session: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    remove_by(store, id, &by(session), events)
}

/// [`remove`], and the row's owner told: a person's withdrawal is no verdict, so the gate's wake
/// never says it, and the session that put the row up would otherwise wait on it for ever.
pub fn remove_told(
    store: &Store,
    id: &str,
    session: &str,
    events: &dyn Fn(SessionEvent),
    door: &dyn super::serve::QueueDoor,
) -> Result<String, String> {
    let row = match find(store, id) {
        Ok(Found::Review(r)) => Some(r),
        _ => None,
    };
    let said = remove(store, id, session, events)?;
    let Some(r) = row else {
        return Ok(said);
    };
    Ok(match tell_withdrawn(store, door, &r, &by(session)) {
        Some(told) => format!("{said}; {told}"),
        None => said,
    })
}

/// Tell [`waits::withdrawn_recipients`] that `r` is withdrawn. `None` when there was nobody.
pub fn tell_withdrawn(
    store: &Store,
    door: &dyn super::serve::QueueDoor,
    r: &ReviewRow,
    who: &str,
) -> Option<String> {
    let waiters =
        waits::take(store, &r.repository, &Waiting::Row(r.id.clone())).unwrap_or_default();
    let owner = super::root_session(store, &r.session_id);
    let roots = door.repository_roots(&r.repository);
    let to = waits::withdrawn_recipients(&waiters, &owner, waits::session_of(who), &roots, |s| {
        door.session_live(s)
    });
    if to.is_empty() {
        return None;
    }
    let text = waits::withdrawn_notice(r, actor(who));
    let mut told: Vec<String> = Vec::new();
    for s in &to {
        match door.deliver_session(s, &text) {
            Ok(_) => told.push(format!("`{s}`")),
            Err(e) => eprintln!(
                "  merge queue: `{s}` was not told `{}` is withdrawn: {e}",
                r.id
            ),
        }
    }
    (!told.is_empty()).then(|| format!("told {}", told.join(", ")))
}

/// [`remove`], with the mover named whole.
pub fn remove_by(
    store: &Store,
    id: &str,
    who: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let why = format!(
        "withdrawn by the {}; the branch and its worktree stay",
        actor(who)
    );
    withdraw_by(store, id, who, &why, events)
}

/// Take a row out, in the mover's own words - [`remove`]'s body, and the `queue` tool's
/// `withdraw`, where `who` is `agent:<session>` and `why` the model's reason.
pub fn withdraw_by(
    store: &Store,
    id: &str,
    who: &str,
    why: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let who = who.to_string();
    match find(store, id)? {
        Found::Review(r) => {
            // An `approved` row is withdrawable when NOTHING is landing it: the row that started
            // this was approved, its landing withdrawn, its branch force-pushed, and then every
            // door refused - the state read *waiting to land* for ever and not even the operator
            // could clear it. What is still landing the branch is the landing's to take out
            // (`rm m-…`), so this names that row rather than moving both underneath it.
            if r.state == ReviewState::Approved {
                let merges = store
                    .merge_rows(Some(&r.repository))
                    .map_err(|e| e.to_string())?;
                if let Some(m) = super::landing_in_line(&merges, &r.id) {
                    return Err(format!(
                        "`{}` is approved and `{}` is still landing it ({}): `rm {}` takes the \
                         landing out of line, and then this row is clearable",
                        r.id,
                        m.id,
                        m.state.as_str(),
                        m.id
                    ));
                }
            } else if !matches!(
                r.state,
                ReviewState::Waiting
                    | ReviewState::Reviewing
                    | ReviewState::Blocked
                    | ReviewState::Rejected
                    | ReviewState::CannotDecide
            ) {
                return Err(format!("`{}` is `{}`", r.id, r.state.as_str()));
            }
            let why = why.to_string();
            let ok = store
                .move_review(
                    &r.id,
                    r.state,
                    ReviewState::Withdrawn,
                    &Move::new(&who, why.clone()).set("owner", ""),
                    now_ms(),
                )
                .map_err(|e| e.to_string())?;
            if !ok {
                return Err(format!("`{}` moved while you asked; look again", r.id));
            }
            announce(events, "review", &r.id, "withdrawn", &why);
            Ok(format!("`{}` withdrawn from the review queue", r.branch))
        }
        Found::Merge(m) => withdraw_merge(store, &m, why, &who, events),
    }
}

/// Why a published gate row has no daemon behind it now, or `None` while its owner holds the lease.
fn gate_gone_now(store: &Store, gate: &LiveGate) -> Option<String> {
    let lease = store.queue_lease(&gate.repository).ok().flatten();
    super::lease::gate_gone(gate, lease.as_ref(), now_ms())
}

/// Kill the gate's process group (on this box) and clear its row, recording what happened. A worker
/// that still exists learns of the stop through the transition, so its verdict is `stopped`.
fn stop_gate_now(
    store: &Store,
    gate: &LiveGate,
    who: &str,
    why: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    if gate.host.starts_with("local") && gate.pid > 0 {
        super::gate::kill_process_group(gate.pid);
    }
    if gate_gone_now(store, gate).is_some() {
        let said = super::desk::gate_died_words(gate);
        let full = format!("{said} ({why})");
        store
            .gate_died(&gate.repository, &gate.run_id, who, &full, now_ms())
            .map_err(|e| e.to_string())?;
        announce(events, "gate", &gate.run_id, "died", &said);
        return Ok(said);
    }
    store
        .gate_stopped(&gate.repository, &gate.run_id, who, why, now_ms())
        .map_err(|e| e.to_string())?;
    let said = format!("{} by {who}: {why}", super::serve::STOPPED);
    announce(events, "gate", &gate.run_id, "stopped", &said);
    Ok(format!(
        "the gate of {} is stopped and its row cleared: {said}",
        gate.repository
    ))
}

/// Stop the gate this repository is running - `queue`'s `stop`, and what withdrawing a gated row does
/// first. A real step group is killed and the row cleared; a worker-driven gate is asked to stop.
pub fn stop_by(
    store: &Store,
    repository: &str,
    who: &str,
    why: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let Some(gate) = store.live_gate(repository).map_err(|e| e.to_string())? else {
        return Err(format!(
            "no gate is running in {repository} now. What is gated, and what it is doing, is what \
             `queue` with `action: \"status\"` prints"
        ));
    };
    may_stop(store, &gate, who)?;
    // A dead row is cleared here; a live one with a spawned step group is killed and cleared too.
    if gate_gone_now(store, &gate).is_some() || gate.pid > 0 {
        let said = stop_gate_now(store, &gate, who, why, events)?;
        return Ok(format!("{said}; the row is cleared"));
    }
    if gate.stopping() {
        return Err(format!(
            "{} already asked this gate to stop ({}), and its worker has not killed it yet",
            gate.stop_by, gate.stop_why
        ));
    }
    let asked = store
        .ask_gate_stop(repository, &gate.run_id, who, why)
        .map_err(|e| e.to_string())?;
    if !asked {
        return Err(format!(
            "the gate of {repository} ended while you asked; `queue` with `action: \"status\"` \
             shows what is there now"
        ));
    }
    let said = format!("{} by {who}: {why}", super::serve::STOPPED);
    announce(events, "gate", &gate.run_id, "stopping", &said);
    Ok(format!(
        "the gate of {repository} is asked to stop: {}. Its worker kills it on its next pass, and \
         the verdict it then writes is `stopped` - nothing is judged about the code, and what the \
         gate was for goes back in line with your words on it",
        super::desk::gate_said(&gate, now_ms(), "")
    ))
}

/// Whether `who` may stop this gate: the operator any; an agent or a bridge its own row's, or a
/// target it re-gated itself (`regate` asks for that gate, and the target's history says so).
fn may_stop(
    store: &Store,
    gate: &letibot_tokencore::store::LiveGate,
    who: &str,
) -> Result<(), String> {
    if gate.entries().is_empty() {
        // A target's own tip: who asked for the gate on it is the last move INTO `gating`, and a gate
        // the queue started for itself was asked for by the queue - the operator's, not an agent's.
        let by = store
            .transitions("target", &gate.target)
            .map_err(|e| e.to_string())?
            .into_iter()
            .rev()
            .find(|t| t.to_state == HealthState::Gating.as_str())
            .map(|t| t.by)
            .unwrap_or_default();
        return may(
            Verb::Stop,
            who,
            &Facts {
                author: &by,
                parked_by: "",
                withdrawn: false,
            },
        );
    }
    for id in gate.entries() {
        let row = store.merge_row(id).map_err(|e| e.to_string())?;
        let author = row
            .and_then(|m| store.review_row(&m.review_id).ok().flatten())
            .map(|r| r.session_id)
            .unwrap_or_default();
        may(
            Verb::Stop,
            who,
            &Facts {
                author: &author,
                parked_by: "",
                withdrawn: false,
            },
        )?;
    }
    Ok(())
}

/// The parked rows a sweep acts on, by id: rejected, undecided and blocked reviews; failed, timed
/// out, conflicted and blocked landings.
fn parked(store: &Store, repository: Option<&str>) -> Result<Vec<String>, String> {
    let reviews = store.review_rows(repository).map_err(|e| e.to_string())?;
    let merges = store.merge_rows(repository).map_err(|e| e.to_string())?;
    Ok(reviews
        .into_iter()
        .filter(|r| {
            r.kind == ReviewKind::Branch
                && matches!(
                    r.state,
                    ReviewState::Rejected | ReviewState::CannotDecide | ReviewState::Blocked
                )
        })
        .map(|r| r.id)
        .chain(
            merges
                .into_iter()
                .filter(|m| {
                    matches!(
                        m.state,
                        MergeState::Failed
                            | MergeState::TimedOut
                            | MergeState::Conflict
                            | MergeState::Blocked
                    )
                })
                .map(|m| m.id),
        )
        .collect())
}

/// `/queue reset [ID]` - restart one parked row, or every one in `repository` (`None`: every
/// repository's).
pub fn reset(
    store: &Store,
    id: Option<&str>,
    repository: Option<&str>,
    session: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    reset_by(store, id, repository, &by(session), events)
}

/// [`reset`], with the mover named whole.
pub fn reset_by(
    store: &Store,
    id: Option<&str>,
    repository: Option<&str>,
    who: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let (mut out, scope) = if let Some(id) = id {
        let said = restart_by(store, id, who, events)?;
        let repo = repository
            .map(str::to_string)
            .or_else(|| row_repository(store, id));
        (said, repo)
    } else {
        let ids = parked(store, repository)?;
        let n = ids
            .iter()
            .filter(|id| restart_by(store, id, who, events).is_ok())
            .count();
        (
            format!("{n} parked row(s) restarted"),
            repository.map(str::to_string),
        )
    };
    // Reset is also the operator's way out of a gate that is stuck or whose daemon died: kill its
    // process group where it is on this box and clear the published row.
    let mut stopped: Vec<String> = Vec::new();
    for gate in store.live_gates().map_err(|e| e.to_string())? {
        if scope.as_deref().is_some_and(|r| r != gate.repository) {
            continue;
        }
        may_stop(store, &gate, who)?;
        stopped.push(stop_gate_now(store, &gate, who, "reset", events)?);
    }
    for s in stopped {
        out.push_str(&format!("; {s}"));
    }
    Ok(out)
}

/// `/queue clean [ID]` - withdraw one parked row, or every one in `repository` (`None`: every
/// repository's). Nothing is deleted.
pub fn clean(
    store: &Store,
    id: Option<&str>,
    repository: Option<&str>,
    session: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    clean_by(store, id, repository, &by(session), events)
}

/// [`clean`], with the mover named whole.
pub fn clean_by(
    store: &Store,
    id: Option<&str>,
    repository: Option<&str>,
    who: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    if let Some(id) = id {
        return remove_by(store, id, who, events);
    }
    let ids = parked(store, repository)?;
    let n = ids
        .iter()
        .filter(|id| remove_by(store, id, who, events).is_ok())
        .count();
    Ok(format!(
        "{n} parked row(s) withdrawn — kept in the history, gone from the queues"
    ))
}

/// Gate the target's tip again, even when that tip was already judged.
pub fn regate(
    store: &Store,
    repository: &str,
    target: &str,
    who: &str,
    events: &dyn Fn(SessionEvent),
) -> Result<String, String> {
    let repo = Path::new(repository);
    let tip = git::branch_head(repo, target).ok_or_else(|| {
        format!("`{target}` does not exist in {repository}, so there is no tip to gate")
    })?;
    let before = store
        .target_health(repository, target)
        .map_err(|e| e.to_string())?;
    let was = match &before {
        Some(h) if h.sha == tip => format!("it was `{}` at this tip", h.state.as_str()),
        Some(h) => format!(
            "it was `{}` at {}, and the tip is {tip} now",
            h.state.as_str(),
            h.sha
        ),
        None => "it was never gated".to_string(),
    };
    let was_red = before
        .as_ref()
        .is_some_and(|h| h.sha == tip && super::serve::halts_reviews(h));
    let why = match was_red {
        true => format!(
            "re-gate asked by {who}: {was}; {}",
            super::serve::STILL_HALTED
        ),
        false => format!("re-gate asked by {who}: {was}"),
    };
    store
        .set_target_health(
            &TargetHealth {
                repository: repository.to_string(),
                target: target.to_string(),
                sha: tip.clone(),
                state: HealthState::Gating,
                checked_ms: now_ms(),
                evidence: why.clone(),
                gate_steps: vec![],
            },
            who,
        )
        .map_err(|e| e.to_string())?;
    // A person who regates restarts the automatic budget: the cause is theirs to have fixed, and
    // the next park of this tip is news again.
    for key in [
        regates_key(repository, target, &tip),
        parked_key(repository, target, &tip),
    ] {
        store.untell_prefix(&key).map_err(|e| e.to_string())?;
    }
    announce(events, "target", target, "gating", &why);
    // The asker is woken with the verdict: a re-gate whose answer nobody is told is a poll, and
    // that is the whole of what this verb was for.
    watch(store, repository, &Waiting::Target(target.to_string()), who);
    // Who will run it: a re-gate nobody serves is a row that says `gating` for ever.
    let leases = store.queue_leases().map_err(|e| e.to_string())?;
    let served = leases.iter().any(|l| {
        l.repository == repository
            && now_ms().saturating_sub(l.heartbeat_ms) < super::lease::LEASE_TTL_MS
    });
    Ok(if served {
        format!(
            "`{target}` at {tip} is gated again ({was}); the queue's worker for {repository} runs \
             it on its next pass, and the pane shows the verdict"
        )
    } else {
        format!(
            "`{target}` at {tip} is marked for a gate ({was}) — but NO daemon holds the queue \
             lease of {repository} now, so nothing runs it until one that serves it starts"
        )
    })
}

/// How long a tip whose gate was killed at its cap `kills` times waits before a daemon taking the
/// queue gates it again: 15 minutes, doubled per kill, at most 8 hours.
pub fn killed_backoff_ms(kills: u32) -> u64 {
    const BASE: u64 = 15 * 60 * 1000;
    const CAP: u64 = 8 * 60 * 60 * 1000;
    BASE.saturating_mul(1u64 << kills.saturating_sub(1).min(16))
        .min(CAP)
}

/// The `queue_told` key counting the times one tip has been gated again without a person -
/// [`regate_at_start`]'s budget, kept in the store because the loop it bounds outlives a restart.
pub fn regates_key(repository: &str, target: &str, sha: &str) -> String {
    format!("regates:{repository}:{target}:{sha}")
}

/// The warning code a tip whose automatic re-gates are spent is said under: the queue has stopped
/// gating it by itself, and what a head styles as *a person has to act*.
pub const PARKED: &str = "target_parked";

/// The `queue_told` key that says a tip has been parked for a person because its automatic
/// re-gates are spent - once per tip, not once per lease take.
pub fn parked_key(repository: &str, target: &str, sha: &str) -> String {
    format!("parked:{repository}:{target}:{sha}")
}

/// How long a judged tip waits before it is gated again, `made` re-gates into it: ten minutes,
/// doubled per re-gate, at most four hours. A daemon restart is a moment, not a reason to run a
/// whole suite again at once.
pub fn regate_backoff_ms(made: u32) -> u64 {
    const BASE: u64 = 10 * 60 * 1000;
    const CAP: u64 = 4 * 60 * 60 * 1000;
    BASE.saturating_mul(1u64 << made.saturating_sub(1).min(16))
        .min(CAP)
}

/// What [`regate_at_start`] decided about the tips it found judged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtStart {
    /// The tips handed back to the gate now.
    pub regated: Vec<String>,
    /// `(target, sentence)` for each tip whose automatic re-gates are spent. The sentence is news
    /// only once per tip, so the caller rings it once.
    pub parked: Vec<(String, String)>,
}

/// What a daemon re-gates when it takes a repository's lease: a tip whose last verdict was `red`
/// or `timed_out` is gated again at most `settings.gate_regates` times, each after a growing wait,
/// and then it waits for a person. A `blocked` tip has no gate of its own to spend - the gate never
/// ran - so it keeps the rule it had.
///
/// `now` is the caller's clock and `settings` the project's `[queue]`, so a test can walk hours of
/// lease takes without sleeping through them.
pub fn regate_at_start(
    store: &Store,
    repository: &str,
    who: &str,
    settings: &super::settings::QueueSettings,
    now: u64,
) -> Result<AtStart, String> {
    let mut out = AtStart::default();
    // Default-off: taking the queue is not a person asking for a gate. Only the project's opt-in
    // lets a new lease holder spend a whole gate on a judged tip by itself.
    if !settings.auto_gate {
        return Ok(out);
    }
    for h in store.target_healths().map_err(|e| e.to_string())? {
        if h.repository != repository
            || !matches!(
                h.state,
                HealthState::Red | HealthState::Blocked | HealthState::TimedOut
            )
        {
            continue;
        }
        // A gate killed at its memory cap is retried less often each time: with the same cap it
        // dies the same way, and every lease take re-ran it at once.
        if h.state == HealthState::Blocked
            && h.evidence.starts_with(super::gate::GATE_KILLED)
            && let Ok(Some(t)) =
                store.told(&super::serve::killed_key(repository, &h.target, &h.sha))
            && now.saturating_sub(t.at_ms) < killed_backoff_ms(t.count)
        {
            continue;
        }
        // A verdict the gate read cost the box a whole suite. Only the budget below may spend
        // another: a restart, a flapping lease or a second daemon is not a verdict.
        if matches!(h.state, HealthState::Red | HealthState::TimedOut) {
            let key = regates_key(repository, &h.target, &h.sha);
            let made = store.told(&key).map_err(|e| e.to_string())?;
            let count = made.map(|t| t.count).unwrap_or(0);
            if count >= settings.gate_regates {
                if let Some(parked) = park(store, &h, who, count, now).map_err(|e| e.to_string())? {
                    out.parked.push(parked);
                }
                continue;
            }
            if let Some(t) = made
                && now.saturating_sub(t.at_ms) < regate_backoff_ms(count)
            {
                continue;
            }
            store.tell_again(&key, now).map_err(|e| e.to_string())?;
        }
        let mut why = format!(
            "re-gated as this daemon took the queue: the last verdict was `{}` at {}",
            h.state.as_str(),
            h.sha
        );
        if h.state == HealthState::Red {
            why = format!("{why}; {}", super::serve::STILL_HALTED);
        }
        store
            .set_target_health(
                &TargetHealth {
                    state: HealthState::Gating,
                    checked_ms: now,
                    evidence: why,
                    gate_steps: vec![],
                    ..h.clone()
                },
                who,
            )
            .map_err(|e| e.to_string())?;
        out.regated.push(h.target);
    }
    Ok(out)
}

/// Park a tip whose automatic re-gates are spent. Its row keeps the verdict it earned - a red tip
/// still halts its review queue - and says instead that the queue has stopped gating it by itself.
/// The sentence comes back once per tip, so a flapping lease cannot make it news twice.
fn park(
    store: &Store,
    h: &TargetHealth,
    who: &str,
    made: u32,
    now: u64,
) -> Result<Option<(String, String)>, String> {
    let news = store
        .tell_once(&parked_key(&h.repository, &h.target, &h.sha), now)
        .map_err(|e| e.to_string())?;
    if !news {
        return Ok(None);
    }
    let why = parked_words(h, made, now);
    store
        .set_target_health(
            &TargetHealth {
                checked_ms: now,
                evidence: why.clone(),
                ..h.clone()
            },
            who,
        )
        .map_err(|e| e.to_string())?;
    Ok(Some((h.target.clone(), why)))
}

/// The words a parked tip carries: that the queue has stopped gating it by itself, and the two
/// things that start it again - a new tip, or a person.
pub fn parked_words(h: &TargetHealth, made: u32, now: u64) -> String {
    let at = letibot_claude::handover::iso_ts(now);
    format!(
        "the gate was run again automatically {made} time(s) on this tip and the verdict is still \
         `{}` at {at}, so the queue stops gating it on its own and a person has to act (fix the \
         cause, then `queue` with `action: \"regate\"`); a new tip is gated as usual",
        h.state.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mergequeue::serve::tests::{TempDir, repo};
    use letibot_tokencore::store::{MergePriority, NewReview};

    fn parked_review(store: &Store, id: &str, repository: &str) {
        store
            .enqueue_review(
                &NewReview {
                    id: id.into(),
                    repository: repository.into(),
                    target: "main".into(),
                    kind: ReviewKind::Branch,
                    session_id: "s-x".into(),
                    branch: format!("agent/{id}"),
                    worktree: None,
                    base_sha: String::new(),
                    head_sha: "abc".into(),
                    brief: String::new(),
                    priority: MergePriority::Subagent,
                    fixes: None,
                    evidence: String::new(),
                },
                "test",
                1,
            )
            .unwrap();
        assert!(
            store
                .move_review(
                    id,
                    ReviewState::Waiting,
                    ReviewState::Rejected,
                    &Move::new("test", "rejected"),
                    2,
                )
                .unwrap()
        );
    }

    fn state(store: &Store, id: &str) -> ReviewState {
        store.review_row(id).unwrap().unwrap().state
    }

    /// `/queue clean` in one project's session sweeps that project's queue only - before, the sweep
    /// read every repository's parked rows. A row of another repository named by id is refused with
    /// the line that reaches it; `/queue all` is the explicit way to every repository.
    #[test]
    fn the_sweeps_and_the_row_verbs_stay_in_the_sessions_repository() {
        let dir = TempDir::new("verbs-scope");
        let mine = repo(&dir.0);
        let key = git::repository_key(&mine).unwrap();
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        parked_review(&store, "r-mine", &key);
        parked_review(&store, "r-theirs", "/elsewhere/other");

        let here = scope_repository(&mine, &QueueScope::Here).unwrap();
        assert_eq!(here.as_deref(), Some(key.as_str()));
        let said = clean(&store, None, here.as_deref(), "s-1", &|_| {}).unwrap();
        assert!(said.starts_with("1 parked"), "{said}");
        assert_eq!(state(&store, "r-mine"), ReviewState::Withdrawn);
        assert_eq!(
            state(&store, "r-theirs"),
            ReviewState::Rejected,
            "another repository's row is not this session's to sweep"
        );

        let refused = in_scope(&store, "r-theirs", here.as_deref()).unwrap_err();
        assert!(
            refused.contains("/elsewhere/other") && refused.contains("/queue all"),
            "{refused}"
        );
        assert!(in_scope(&store, "r-mine", here.as_deref()).is_ok());

        // Explicitly every repository.
        let all = scope_repository(&mine, &QueueScope::All).unwrap();
        assert!(in_scope(&store, "r-theirs", all.as_deref()).is_ok());
        clean(&store, None, all.as_deref(), "s-1", &|_| {}).unwrap();
        assert_eq!(state(&store, "r-theirs"), ReviewState::Withdrawn);

        // A path names one repository - a worktree path or a subdirectory means its repository.
        std::fs::create_dir_all(mine.join("sub")).unwrap();
        let named = QueueScope::Repo(mine.join("sub").display().to_string());
        assert_eq!(
            scope_repository(&dir.0, &named).unwrap().as_deref(),
            Some(key.as_str())
        );
    }

    /// A session of no repository is told so, and offered `/queue all`.
    #[test]
    fn a_session_outside_every_repository_is_told_and_offered_all() {
        let dir = TempDir::new("verbs-none");
        let empty = dir.0.join("nothing-here");
        std::fs::create_dir_all(&empty).unwrap();
        let why = scope_repository(&empty, &QueueScope::Here).unwrap_err();
        assert!(
            why.contains("in no repository") && why.contains("/queue all"),
            "{why}"
        );
    }

    /// A session of a one-org project folder acts in each of its repositories. Both repositories
    /// are the session's scope; a row of either is in scope in its own; a row of a repository
    /// outside the folder is still refused.
    #[test]
    fn a_one_org_folder_scopes_a_verb_to_each_of_its_repositories() {
        let dir = TempDir::new("verbs-many");
        let org = dir.0.join("stroppy-io");
        let child = |name: &str, url: &str| {
            let p = org.join(name);
            std::fs::create_dir_all(&p).unwrap();
            git::git(&p, &["init", "-q", "-b", "main"]).unwrap();
            git::git(&p, &["remote", "add", "origin", url]).unwrap();
            std::fs::canonicalize(p).unwrap()
        };
        let a = child("a", "https://github.com/stroppy-io/a.git");
        let b = child("b", "git@github.com:stroppy-io/b.git");
        let (ka, kb) = (
            git::repository_key(&a).unwrap(),
            git::repository_key(&b).unwrap(),
        );
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        parked_review(&store, "r-a", &ka);
        parked_review(&store, "r-b", &kb);
        parked_review(&store, "r-theirs", "/elsewhere/other");

        let scopes = scope_repositories(&org, &QueueScope::Here).unwrap();
        assert_eq!(scopes.len(), 2, "{scopes:?}");
        assert!(scopes.contains(&Some(ka.clone())) && scopes.contains(&Some(kb.clone())));
        assert_eq!(row_repository(&store, "r-b").as_deref(), Some(kb.as_str()));
        assert!(in_scope(&store, "r-b", Some(&kb)).is_ok());
        let theirs = row_repository(&store, "r-theirs").unwrap();
        assert!(
            !scopes.contains(&Some(theirs)),
            "a row of a repository outside the folder is in none of its scopes"
        );
        assert!(
            scope_repository(&org, &QueueScope::Here).is_err(),
            "no single one"
        );
    }

    /// A merge row of `s-x`'s review, approved by a reviewer.
    fn landing(store: &Store, id: &str) -> String {
        parked_review(store, id, "/r");
        assert!(
            store
                .move_review(
                    id,
                    ReviewState::Rejected,
                    ReviewState::Reviewing,
                    &Move::new("test", "back"),
                    3,
                )
                .unwrap()
        );
        let merge_id = format!("m-{id}");
        assert!(
            store
                .approve_review(
                    id,
                    &Approval {
                        expect: ReviewState::Reviewing,
                        expect_owner: None,
                        reviewed_sha: "abc".into(),
                        reviewed_base: String::new(),
                        by: "reviewer:r1".into(),
                        reasons: vec![],
                        files: vec![],
                        commands: vec![],
                        why: "fine".into(),
                        merge_id: merge_id.clone(),
                    },
                    4,
                )
                .unwrap()
        );
        merge_id
    }

    fn merge_state(store: &Store, id: &str) -> MergeState {
        store
            .merge_rows(None)
            .unwrap()
            .into_iter()
            .find(|m| m.id == id)
            .unwrap()
            .state
    }

    /// The operator's veto stands against the author's restart; only the operator undoes it.
    #[test]
    fn agent_restart_cannot_undo_operator_veto() {
        let dir = TempDir::new("verbs-veto");
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        let m = landing(&store, "r-v");
        let no_line = |_: &str, _: &str| -> Result<String, String> { Ok(String::new()) };
        veto(&store, &m, "not this", "s-op", &no_line, &|_| {}).unwrap();
        assert_eq!(merge_state(&store, &m), MergeState::Withdrawn);
        let e = restart_by(&store, &m, "agent:s-x", &|_| {}).expect_err("the author's restart");
        assert!(e.contains("only the operator restarts it"), "{e}");
        let e = restart_by(&store, &m, "bridge:cc", &|_| {}).expect_err("the bridge's restart");
        assert!(e.contains("only the operator"), "{e}");
        assert_eq!(merge_state(&store, &m), MergeState::Withdrawn);
        restart(&store, &m, "s-op", &|_| {}).expect("the operator's own");
        assert_eq!(merge_state(&store, &m), MergeState::Queued);

        // A review the operator vetoed is the operator's to restart too.
        parked_review(&store, "r-w", "/r");
        assert!(
            store
                .move_review(
                    "r-w",
                    ReviewState::Rejected,
                    ReviewState::Waiting,
                    &Move::new("test", "back"),
                    3,
                )
                .unwrap()
        );
        veto(&store, "r-w", "no", "s-op", &no_line, &|_| {}).unwrap();
        assert!(restart_by(&store, "r-w", "agent:s-x", &|_| {}).is_err());
        assert_eq!(state(&store, "r-w"), ReviewState::Rejected);
    }

    /// An agent restarts its own parked rows and nobody else's; a withdrawn row is the operator's.
    #[test]
    fn an_agent_restarts_only_its_own_rows() {
        let dir = TempDir::new("verbs-own");
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        parked_review(&store, "r-o", "/r");
        let e = restart_by(&store, "r-o", "agent:s-other", &|_| {}).expect_err("not its row");
        assert!(e.contains("only its own rows"), "{e}");
        restart_by(&store, "r-o", "agent:s-x", &|_| {}).expect("its own row");
        assert_eq!(state(&store, "r-o"), ReviewState::Waiting);
        let m = landing(&store, "r-p");
        withdraw_by(&store, &m, "agent:s-x", "stale", &|_| {}).unwrap();
        let e = restart_by(&store, &m, "agent:s-x", &|_| {}).expect_err("withdrawn");
        assert!(e.contains("a withdrawn row"), "{e}");
    }

    /// A hold the BOX keeps - a VM slot, a reviewer host's room, a tree that could not be made - is
    /// not a person's to lift: only a model limit is, because the provider's window can be raised by
    /// hand. Asking anyway is refused by name, and the row keeps its hold.
    #[test]
    fn a_restart_lifts_a_model_limit_and_not_the_boxs_own_waits() {
        use crate::mergequeue::{capacity, model_limit, review};
        let dir = TempDir::new("verbs-holds");
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        let until = crate::mergequeue::gate::now_ms() + 600_000;
        let held_rows = [
            ("r-slot", capacity::WAITING_FOR_SLOT),
            ("r-room", capacity::WAITING_FOR_ROOM),
            ("r-tree", review::WAITING_FOR_TREE),
            ("r-limit", model_limit::WAITING_FOR_LIMIT),
        ];
        for (id, clause) in held_rows {
            parked_review(&store, id, "/r");
            assert!(
                store
                    .move_review(
                        id,
                        ReviewState::Rejected,
                        ReviewState::Waiting,
                        &Move::new("test", "back"),
                        3,
                    )
                    .unwrap()
            );
            assert!(
                store
                    .move_review(
                        id,
                        ReviewState::Waiting,
                        ReviewState::Waiting,
                        &Move::new("test", format!("{clause}: held for a while"))
                            .set("failure", format!("{clause}: held for a while"))
                            .set("deadline_ms", until),
                        4,
                    )
                    .unwrap()
            );
        }
        for id in ["r-slot", "r-room", "r-tree"] {
            let e = restart_by(&store, id, "operator:dead", &|_| {}).expect_err(id);
            assert!(
                e.contains("waits for the box"),
                "{id} says what holds it rather than that it is not parked: {e}"
            );
            let r = store.review_row(id).unwrap().unwrap();
            assert_eq!(r.state, ReviewState::Waiting, "{id} is not moved");
            assert_eq!(r.deadline_ms, Some(until), "{id} keeps its hold");
        }
        restart_by(&store, "r-limit", "operator:dead", &|_| {}).expect("a limit is a person's");
        let r = store.review_row("r-limit").unwrap().unwrap();
        assert_eq!(r.deadline_ms, None, "the hold came off: {:?}", r);
        assert!(r.failure.is_empty(), "{:?}", r.failure);
    }

    /// A row the queue wrote itself - a red main's review - has no author, so no session owns it;
    /// any agent of the project may restart it, the way the operator would.
    #[test]
    fn an_agent_restarts_a_row_the_queue_wrote() {
        let row = Facts {
            author: "",
            parked_by: "queue:d",
            withdrawn: false,
        };
        assert_eq!(may(Verb::Restart, "agent:s-any", &row), Ok(()));
        let parked = Facts {
            parked_by: "operator:s-op",
            ..row
        };
        assert!(
            may(Verb::Restart, "agent:s-any", &parked).is_err(),
            "the operator's park stays theirs"
        );
    }

    /// `landed_local` was a dead end: the branch is on the target and the push failed, and both
    /// `rm` and the queue refused it. `rm` takes it out, and the queue settles it on origin.
    #[test]
    fn a_landed_local_row_can_be_removed() {
        let dir = TempDir::new("verbs-landed-local");
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        let m = landing(&store, "r-ll");
        let gating = Move::new("test/a", "gating").set("owner", "test/a");
        assert!(
            store
                .move_merge(&m, MergeState::Queued, MergeState::Gating, &gating, 5)
                .unwrap()
        );
        let local = Move::new("test/a", "the push FAILED").set("landed_sha", "abc");
        assert!(
            store
                .move_merge(&m, MergeState::Gating, MergeState::LandedLocal, &local, 6)
                .unwrap()
        );
        assert_eq!(merge_state(&store, &m), MergeState::LandedLocal);
        withdraw_by(&store, &m, "s-op", "done with it", &|_| {}).expect("rm takes it out");
        assert_eq!(merge_state(&store, &m), MergeState::Withdrawn);
    }

    /// Every verb x actor pair the table rules on, against one row of each kind.
    #[test]
    fn the_verb_actor_state_table_is_exhaustive() {
        let row = |author, parked_by, withdrawn| Facts {
            author,
            parked_by,
            withdrawn,
        };
        let agents = row("s-x", "queue:d", false);
        let bridges = row("bridge:cc", "queue:d", false);
        for verb in [Verb::Approve, Verb::Restart] {
            for r in [&agents, &bridges, &row("s-x", "operator:s", true)] {
                assert!(may(verb, "operator:s", r).is_ok());
            }
        }
        assert!(may(Verb::Approve, "bridge:cc", &agents).is_ok());
        assert!(may(Verb::Approve, "bridge:cc", &bridges).is_err());
        assert!(may(Verb::Approve, "bridge:other", &bridges).is_err());
        assert!(may(Verb::Approve, "agent:s-x", &agents).is_err());
        assert!(may(Verb::Restart, "agent:s-x", &agents).is_ok());
        assert!(may(Verb::Restart, "agent:s-y", &agents).is_err());
        assert!(may(Verb::Restart, "bridge:cc", &bridges).is_ok());
        assert!(may(Verb::Restart, "bridge:cc", &row("s-x", "operator:s", false)).is_err());
        assert!(may(Verb::Restart, "agent:s-x", &row("s-x", "agent:s-x", true)).is_err());
        // A stop is the gate's own: an agent's row, a bridge's, or the operator's any.
        assert!(
            may(
                Verb::Stop,
                "operator:s",
                &row("somebody-else", "queue:d", false)
            )
            .is_ok()
        );
        assert!(may(Verb::Stop, "agent:s-x", &agents).is_ok());
        assert!(may(Verb::Stop, "agent:s-y", &agents).is_err());
        assert!(may(Verb::Stop, "bridge:cc", &bridges).is_ok());
        assert!(may(Verb::Stop, "bridge:other", &bridges).is_err());
    }

    /// A target's gate belongs to whoever re-gated it: `regate` is a move into `gating` on the
    /// target's history, and the session that asked may stop the gate that answers it.
    #[test]
    fn a_targets_gate_is_stopped_by_the_session_that_re_gated_it() {
        let dir = TempDir::new("verbs-target-gate");
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        store
            .acquire_queue_lease(
                "/r",
                crate::mergequeue::lease::this_daemon(),
                now_ms(),
                crate::mergequeue::lease::LEASE_TTL_MS,
            )
            .unwrap();
        store
            .set_target_health(
                &TargetHealth {
                    repository: "/r".into(),
                    target: "main".into(),
                    sha: "abc".into(),
                    state: HealthState::Gating,
                    checked_ms: 1,
                    evidence: "re-gate asked by agent:s-r".into(),
                    gate_steps: vec![],
                },
                "agent:s-r",
            )
            .unwrap();
        store
            .gate_began(&letibot_tokencore::store::LiveGate {
                repository: "/r".into(),
                run_id: "abc-1".into(),
                kind: "target".into(),
                target: "main".into(),
                entry: String::new(),
                sha: "abc".into(),
                host: "local".into(),
                dir: "/w/target".into(),
                step: 1,
                of_step: 2,
                command: "cargo test".into(),
                step_ms: 1,
                started_ms: 1,
                stop_by: String::new(),
                stop_why: String::new(),
                owner: crate::mergequeue::lease::this_daemon().owner.clone(),
                owner_pid: crate::mergequeue::lease::this_daemon().pid,
                owner_host: crate::mergequeue::lease::this_daemon().host.clone(),
                pid: 0,
            })
            .unwrap();
        let refused = stop_by(&store, "/r", "agent:s-other", "not mine", &|_| {})
            .expect_err("another session's re-gate");
        assert!(
            refused.contains("only the gate of its own row") && refused.contains("agent:s-r"),
            "{refused}"
        );
        let said = stop_by(
            &store,
            "/r",
            "agent:s-r",
            "the tip is the wrong one",
            &|_| {},
        )
        .expect("its own re-gate");
        assert!(said.contains("asked to stop"), "{said}");
        let live = store.live_gate("/r").unwrap().unwrap();
        assert!(live.stopping());
        assert_eq!(live.stop_by, "agent:s-r");
    }

    /// The row that started this: approved, its landing withdrawn, its branch force-pushed. Every door
    /// refused it, so not even the operator could clear it. `rm` takes it out and leaves the branch
    /// where it is - and while something IS landing it, `rm` names that row instead.
    #[test]
    fn a_stranded_approval_can_be_taken_out_and_the_branch_stays() {
        use crate::mergequeue::serve::tests::{commit, sh};
        let dir = TempDir::new("verbs-stranded");
        let repo = repo(&dir.0);
        let key = repo.display().to_string();
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        sh(&repo, &["checkout", "-q", "-b", "agent/stranded"]);
        let head = commit(&repo, "s.txt", "s\n", "work");
        sh(&repo, &["checkout", "-q", "main"]);
        store
            .enqueue_review(
                &NewReview {
                    id: "r-stranded".into(),
                    repository: key.clone(),
                    target: "main".into(),
                    kind: ReviewKind::Branch,
                    session_id: "s-x".into(),
                    branch: "agent/stranded".into(),
                    worktree: None,
                    base_sha: String::new(),
                    head_sha: head.clone(),
                    brief: "brief".into(),
                    priority: MergePriority::Subagent,
                    fixes: None,
                    evidence: "enqueued".into(),
                },
                "test",
                1,
            )
            .unwrap();
        assert!(
            store
                .approve_review(
                    "r-stranded",
                    &Approval {
                        expect: ReviewState::Waiting,
                        expect_owner: None,
                        reviewed_sha: head.clone(),
                        reviewed_base: String::new(),
                        by: "reviewer:sub-1".into(),
                        reasons: vec!["fine".into()],
                        files: vec![],
                        commands: vec![],
                        why: "accepted".into(),
                        merge_id: "m-stranded".into(),
                    },
                    2,
                )
                .unwrap()
        );

        // While the landing is in line, the review row is not the thing to take out.
        let refused = remove(&store, "r-stranded", "s-1", &|_| {}).unwrap_err();
        assert!(
            refused.contains("`m-stranded` is still landing it")
                && refused.contains("`rm m-stranded`"),
            "{refused}"
        );
        // An `approved` row is not *parked*, and `restart` names the row that IS the thing to
        // move: the landing, while one is in line.
        let why = restart(&store, "r-stranded", "s-1", &|_| {}).unwrap_err();
        assert!(
            why.contains("`m-stranded` is landing it")
                && why.contains("`rm m-stranded`")
                && !why.contains("`rm r-stranded`"),
            "{why}"
        );

        // The author withdrew the landing, the branch did not move, and the row is stranded.
        assert!(
            store
                .move_merge(
                    "m-stranded",
                    MergeState::Queued,
                    MergeState::Withdrawn,
                    &Move::new("operator:s-op", "the author withdrew the landing"),
                    3,
                )
                .unwrap()
        );
        // Now nothing is landing it, so the row itself is the door's: `restart` says so and `rm`
        // takes it out.
        let why = restart(&store, "r-stranded", "s-1", &|_| {}).unwrap_err();
        assert!(why.contains("`rm r-stranded`"), "{why}");
        let said = remove(&store, "r-stranded", "s-1", &|_| {}).unwrap();
        assert!(said.contains("withdrawn from the review queue"), "{said}");
        assert_eq!(state(&store, "r-stranded"), ReviewState::Withdrawn);
        assert_eq!(
            git::branch_head(&repo, "agent/stranded").as_deref(),
            Some(head.as_str()),
            "the branch stays where it is"
        );
    }

    /// R566: the stop verb kills a live gate process group and clears its row.
    #[test]
    fn stop_kills_a_live_fake_gate_process_and_clears_the_row() {
        use std::os::unix::process::CommandExt;
        let dir = TempDir::new("verbs-stop-kill");
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        store
            .acquire_queue_lease(
                "/r",
                crate::mergequeue::lease::this_daemon(),
                now_ms(),
                crate::mergequeue::lease::LEASE_TTL_MS,
            )
            .unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .expect("the fake gate process starts");
        let pid = child.id();
        store
            .gate_began(&LiveGate {
                repository: "/r".into(),
                run_id: "deadbeef-1".into(),
                kind: "target".into(),
                target: "main".into(),
                entry: String::new(),
                sha: "deadbeefcafe".into(),
                host: "local".into(),
                dir: "/w/target".into(),
                step: 4,
                of_step: 7,
                command: "cargo test".into(),
                step_ms: 1,
                started_ms: 1,
                stop_by: String::new(),
                stop_why: String::new(),
                owner: crate::mergequeue::lease::this_daemon().owner.clone(),
                owner_pid: crate::mergequeue::lease::this_daemon().pid,
                owner_host: crate::mergequeue::lease::this_daemon().host.clone(),
                pid,
            })
            .unwrap();

        let said = stop_by(&store, "/r", "operator:s-op", "the build thrashes", &|_| {})
            .expect("the stop verb");
        assert!(said.contains("stopped"), "{said}");
        assert_eq!(store.live_gate("/r").unwrap(), None, "the row is cleared");
        assert!(
            !crate::mergequeue::lease::process_alive(pid),
            "the fake gate process was killed"
        );
        let _ = child.wait();
    }

    /// R566: the operator's reset also clears a dead gate row whose process group still lives,
    /// after killing that group - what `/queue reset` could not do before.
    #[test]
    fn reset_clears_a_dead_gate_row_and_kills_its_process_group() {
        use std::os::unix::process::CommandExt;
        let dir = TempDir::new("verbs-reset-dead-gate");
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .expect("the fake gate process starts");
        let pid = child.id();
        store
            .gate_began(&LiveGate {
                repository: "/r".into(),
                run_id: "deadbeef-2".into(),
                kind: "target".into(),
                target: "main".into(),
                entry: String::new(),
                sha: "deadbeefcafe".into(),
                host: "local".into(),
                dir: "/w/target".into(),
                step: 4,
                of_step: 7,
                command: "cargo test".into(),
                step_ms: 1,
                started_ms: 1,
                stop_by: String::new(),
                stop_why: String::new(),
                owner: "lab2x1/4000000/0".into(),
                owner_pid: 4_000_000,
                owner_host: crate::mergequeue::lease::this_daemon().host.clone(),
                pid,
            })
            .unwrap();

        let said = reset_by(&store, None, Some("/r"), "operator:s-op", &|_| {}).expect("reset");
        assert!(
            said.contains("died at step 4 (its daemon is gone)"),
            "{said}"
        );
        assert_eq!(store.live_gate("/r").unwrap(), None, "the row is cleared");
        assert!(
            !crate::mergequeue::lease::process_alive(pid),
            "the fake gate process was killed"
        );
        let _ = child.wait();
    }
}
