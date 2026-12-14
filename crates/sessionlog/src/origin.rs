//! Who a session is for, and the one rule every session list groups by. Marks in order:
//! `session.origin`, `parent_session_id`, the review queue's id. The title is not read, so
//! `/rename` cannot move a session between groups.

use crate::is_gatekeeper_session;

/// The identity the MCP bridge attaches under - `letibot-mcp`, the only head on this
/// box that is a program holding a session rather than a person's terminal. Here rather
/// than in the bridge because two crates must agree on it.
pub const MCP_IDENTITY: &str = "letibot-mcp";

/// The identity the browser bridge attaches under. A program holding a head, like
/// [`MCP_IDENTITY`], and one whose words are still the person's - the question a browser page asks
/// goes to the model in their name - so it is NOT an [`is_agent_identity`]. What a program may never
/// do is decide for a person: `letibot_harnessd`'s `waiting::a_persons_head` is the one test of that,
/// and no head attached under this name is a person's.
pub const BROWSER_IDENTITY: &str = "letibot-browser";

/// An identity that is a program and not a person's head: the bridge, a daemon-submitted agent
/// line (`agent:<id>`), or none at all. Unknown is never the operator. [`BROWSER_IDENTITY`] is the
/// program the other way round: it speaks the person's words and decides nothing.
pub fn is_agent_identity(identity: &str) -> bool {
    let id = identity.trim();
    id.is_empty() || id == MCP_IDENTITY || id.starts_with("agent:")
}

/// How a session came to exist, as the daemon wrote it down. A closed vocabulary
/// rather than a free string: a picker groups by it, and a value nobody knows would be a
/// row in no group at all.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    /// The operator's own - a `leticode` start, `/new`, a `--continue`, a head that asked
    /// over the socket. The default, and the answer for a row nothing else claims.
    #[default]
    Operator,
    /// A package started it - a head that is not a terminal, today `letim`'s bridge
    /// ([`MCP_IDENTITY`]). Still a conversation, grouped apart because *they* did not open
    /// it.
    Package,
    /// The review queue's own session - started by the daemon at startup
    /// (`harnessd`'s `sessions::gatekeeper`), one per workspace, whose board is the queue.
    Queue,
    /// A one-shot's - `harnessd --prompt …`, which opens a session, runs the steps, prints
    /// the answers and exits. The session's rows stay, and a run a day for a month is thirty
    /// rows in a list nobody asked for.
    OneShot,
    /// A shadow's record: a second model judging the session it is parented to. It has no
    /// tools and no turns of its own, so it is never a conversation to continue.
    Shadow,
}

impl SessionOrigin {
    /// The store's spelling - `session.origin`, and the wire's (the brief carries it as this
    /// string, so a head sees the same word the database holds).
    pub fn as_str(self) -> &'static str {
        match self {
            SessionOrigin::Operator => "operator",
            SessionOrigin::Package => "package",
            SessionOrigin::Queue => "queue",
            SessionOrigin::OneShot => "one_shot",
            SessionOrigin::Shadow => "shadow",
        }
    }

    /// The store's spelling read back. An unknown word is `None` - *this build cannot say who
    /// that session was for* - rather than a guess, because a guess here is a session drawn in
    /// the wrong group.
    pub fn parse(s: &str) -> Option<Self> {
        // `one-shot` accepted as well as the store's `one_shot`: the column is ours, but a
        // hand-written row or a future rename is not worth a wrong group.
        match s {
            "operator" => Some(SessionOrigin::Operator),
            "package" => Some(SessionOrigin::Package),
            "queue" => Some(SessionOrigin::Queue),
            "one_shot" | "one-shot" => Some(SessionOrigin::OneShot),
            "shadow" => Some(SessionOrigin::Shadow),
            _ => None,
        }
    }

    /// What a head that asked for a session is, from the `ATTACH` it opened with. Keyed
    /// on the identity and not the kind: `remote` is every non-terminal head, the bridge's
    /// and the throwaway `stop-force` connection alike.
    pub fn of_opener(_kind: &str, identity: &str) -> Self {
        if identity == MCP_IDENTITY {
            SessionOrigin::Package
        } else {
            SessionOrigin::Operator
        }
    }
}

/// The groups a session list is drawn in - *mine* first, then one per automatic kind.
/// The order is the point: the operator scrolls to find their own conversations, so those
/// are above every fold and are never folded themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionGroup {
    /// The operator's own conversations.
    Mine,
    /// `task` children, at any depth.
    Subagents,
    /// The review queue's session and everything it spawned.
    ReviewQueue,
    /// Conversations a package started.
    Packages,
    /// What a `--prompt` run left behind.
    OneShot,
    /// The shadows: one per watched session, each judging the session it hangs from.
    Shadow,
}

impl SessionGroup {
    /// Every group, in the order a list draws them. `Mine` is not a fold - the rows are drawn
    /// under it - and the four after it are.
    pub const ALL: [SessionGroup; 6] = [
        SessionGroup::Mine,
        SessionGroup::Subagents,
        SessionGroup::ReviewQueue,
        SessionGroup::Shadow,
        SessionGroup::Packages,
        SessionGroup::OneShot,
    ];

    /// The word a group's row is labelled with.
    pub fn title(self) -> &'static str {
        match self {
            SessionGroup::Mine => "mine",
            SessionGroup::Subagents => "subagents",
            SessionGroup::ReviewQueue => "review queue",
            SessionGroup::Packages => "packages",
            SessionGroup::OneShot => "one-shots",
            SessionGroup::Shadow => "shadows",
        }
    }

    /// One line saying what the group is, drawn under its row - a fold whose contents a
    /// reader has to guess at is a fold they will not open.
    pub fn legend(self) -> &'static str {
        match self {
            SessionGroup::Mine => "the conversations you opened",
            SessionGroup::Subagents => "task children, and their children",
            SessionGroup::ReviewQueue => "the review queue's session and its reviewers",
            SessionGroup::Packages => "conversations a package started (letim)",
            SessionGroup::OneShot => "what a `--prompt` run left behind",
            SessionGroup::Shadow => "a second model's verdicts on the session each one watches",
        }
    }

    /// Whether this group is the operator's own - the one group that is not a fold.
    pub fn is_mine(self) -> bool {
        self == SessionGroup::Mine
    }
}

/// One session, as the grouping rule reads it - the facts a row carries that say what it is.
#[derive(Debug, Clone, Copy)]
pub struct GroupRow<'a> {
    pub id: &'a str,
    /// `Some` for a subagent: the session that spawned it.
    pub parent: Option<&'a str>,
    pub origin: SessionOrigin,
    /// The seat the row recorded, when the reader has it - `gatekeeper` for a review.
    /// `None` where the list carries no role, and then the title's mark is used instead.
    pub role: Option<&'a str>,
    /// The session's title, for the brief cut that a reviewer's row is recognised by. Empty for an
    /// unnamed session.
    pub title: &'a str,
}

/// How far up a parent chain the rule will walk before it decides the chain loops. A child is
/// always created after its parent, so a real chain is short; this is a store somebody edited.
const MAX_DEPTH: usize = 64;

/// Which group `id` is drawn in, from every row in the list: *is this the review
/// queue's work* is a question about the ROOT of the chain, and for a reviewer parented
/// straight on the operator's conversation, about the row itself.
pub fn group_of(rows: &[GroupRow<'_>], id: &str) -> SessionGroup {
    // A shadow is known by its own row, before the parent edge would call it a subagent.
    if rows.iter().find(|r| r.id == id).is_some_and(is_shadow) {
        return SessionGroup::Shadow;
    }
    // The chain, from this row to its root, looking for the queue on the way.
    let mut cur = id;
    for _ in 0..MAX_DEPTH {
        let Some(row) = rows.iter().find(|r| r.id == cur) else {
            break;
        };
        if is_queue_work(row) {
            return SessionGroup::ReviewQueue;
        }
        match row.parent {
            Some(parent) => cur = parent,
            None => break,
        }
    }
    let Some(row) = rows.iter().find(|r| r.id == id) else {
        return SessionGroup::Mine;
    };
    // The parent edge before the origin: a child a package spawned is still a
    // subagent. The queue test above has already taken the reviewers, so what is left
    // here is the operator's own children.
    if row.parent.is_some() {
        return SessionGroup::Subagents;
    }
    match row.origin {
        SessionOrigin::Operator => SessionGroup::Mine,
        SessionOrigin::Package => SessionGroup::Packages,
        SessionOrigin::OneShot => SessionGroup::OneShot,
        SessionOrigin::Queue => SessionGroup::ReviewQueue,
        SessionOrigin::Shadow => SessionGroup::Shadow,
    }
}

/// Is this row a shadow's record - by its origin, or by its seat for a reader that has one.
pub fn is_shadow(row: &GroupRow<'_>) -> bool {
    row.origin == SessionOrigin::Shadow || row.role == Some(crate::SHADOW_SEAT)
}

/// Is this row one of the harness's own agents rather than anything a person or a session opened?
/// A shadow's record, the review queue's session and its reviewers, the notes keeper.
///
/// Every one of them hangs off a parent edge, so a reader that asks *is this a child of mine?*
/// takes them all unless it asks this first: that is what puts a shadow in a subagents pane and
/// in a session list beside the conversation it watches. Every mark is a word the store holds, so
/// a child whose seat is `explore` or `coder` is never one of these.
pub fn is_daemon_helper(row: &GroupRow<'_>) -> bool {
    is_shadow(row) || is_queue_work(row) || is_keeper(row)
}

/// The notes keeper's row: its title is the first line of its brief, as a reviewer's is.
fn is_keeper(row: &GroupRow<'_>) -> bool {
    row.title.starts_with(crate::NOTES_KEEPER_TITLE_PREFIX)
}

impl crate::registry::SessionBrief {
    /// This row's own words, as the grouping rule reads them - so a reader with a brief asks the
    /// same questions a reader with a store row does.
    pub fn group_row(&self) -> GroupRow<'_> {
        GroupRow {
            id: &self.session_id,
            parent: self.parent_session_id.as_deref(),
            origin: self.origin,
            role: Some(self.role.as_str()).filter(|r| !r.is_empty()),
            title: &self.title,
        }
    }

    /// One of the harness's own agents - a shadow, a review, the keeper. See [`is_daemon_helper`].
    pub fn is_daemon_helper(&self) -> bool {
        is_daemon_helper(&self.group_row())
    }

    /// A session `parent` spawned: the parent edge, and NOT one of the harness's own agents.
    ///
    /// The one test every children list reads - the subagents pane, `task_result`'s list, the
    /// bridge's holds - so a shadow is nobody's child and a `task` child is somebody's, whatever
    /// seat its spawn gave it.
    pub fn is_child_of(&self, parent: &str) -> bool {
        !self.is_daemon_helper() && self.parent_session_id.as_deref() == Some(parent)
    }
}

/// Is this row one of the operator's own top-level sessions - the ones `--continue` reopens and
/// a Sessions list shows? One test, so the launcher, the picker and the sidebar cannot differ.
pub fn is_operator_top_level(row: &GroupRow<'_>) -> bool {
    row.parent.is_none()
        && !is_queue_work(row)
        && !is_shadow(row)
        && row.origin == SessionOrigin::Operator
}

/// Is this row the review queue's work? - three marks, and a row needs one: the
/// recorded origin, the id (the fallback for rows older than the column), and the seat or
/// the title of a reviewer parented elsewhere.
fn is_queue_work(row: &GroupRow<'_>) -> bool {
    row.origin == SessionOrigin::Queue
        || is_gatekeeper_session(row.id)
        || row.role == Some(crate::GATEKEEPER_SEAT)
        || row.title.starts_with(crate::GATEKEEPER_TITLE_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::SessionBrief;

    /// A row as the rule reads it, from the three facts most tests here need. The seat and the
    /// title are set by the tests that are about them - `seat` and `titled`.
    struct Seed {
        id: String,
        parent: Option<String>,
        origin: SessionOrigin,
        role: Option<String>,
        title: String,
    }

    fn seed(id: &str, parent: Option<&str>, origin: SessionOrigin) -> Seed {
        Seed {
            id: id.to_string(),
            parent: parent.map(str::to_string),
            origin,
            role: None,
            title: String::new(),
        }
    }

    /// A seeded row with a seat on it - `gatekeeper` for a review.
    fn seated(mut s: Seed, role: &str) -> Seed {
        s.role = Some(role.to_string());
        s
    }

    /// A seeded row with a title on it - a reviewer's is cut from the review brief.
    fn titled(mut s: Seed, title: &str) -> Seed {
        s.title = title.to_string();
        s
    }

    fn rows(all: &[Seed]) -> Vec<GroupRow<'_>> {
        all.iter()
            .map(|s| GroupRow {
                id: &s.id,
                parent: s.parent.as_deref(),
                origin: s.origin,
                role: s.role.as_deref(),
                title: &s.title,
            })
            .collect()
    }

    #[test]
    fn only_a_top_level_operator_row_off_the_queue_is_theirs() {
        let all = [
            seed("s-op", None, SessionOrigin::Operator),
            seed("s-pkg", None, SessionOrigin::Package),
            seed("s-one", None, SessionOrigin::OneShot),
            seed("s-child", Some("s-op"), SessionOrigin::Operator),
            seed("s-gatekeeper-c2f63a0e6a17", None, SessionOrigin::Operator),
            seed("s-q", None, SessionOrigin::Queue),
            seated(
                seed("s-seat", None, SessionOrigin::Operator),
                crate::GATEKEEPER_SEAT,
            ),
        ];
        let mine: Vec<&str> = rows(&all)
            .iter()
            .filter(|r| is_operator_top_level(r))
            .map(|r| r.id)
            .collect();
        assert_eq!(mine, ["s-op"]);
    }

    #[test]
    fn a_shadow_is_its_own_group_and_never_the_operators() {
        let all = [
            seed("s-a", None, SessionOrigin::Operator),
            seed("s-a-shadow", Some("s-a"), SessionOrigin::Shadow),
            seated(
                seed("s-b-shadow", Some("s-a"), SessionOrigin::Operator),
                crate::SHADOW_SEAT,
            ),
            seed("s-task", Some("s-a"), SessionOrigin::Operator),
            seed("s-top-shadow", None, SessionOrigin::Shadow),
        ];
        let rows = rows(&all);
        assert_eq!(group_of(&rows, "s-a-shadow"), SessionGroup::Shadow);
        assert_eq!(group_of(&rows, "s-b-shadow"), SessionGroup::Shadow);
        assert_eq!(group_of(&rows, "s-task"), SessionGroup::Subagents);
        assert_eq!(group_of(&rows, "s-top-shadow"), SessionGroup::Shadow);
        assert!(
            !rows
                .iter()
                .any(|r| r.id.ends_with("shadow") && is_operator_top_level(r))
        );
    }

    #[test]
    fn a_conversation_the_operator_opened_is_theirs() {
        let all = [seed("s-a", None, SessionOrigin::Operator)];
        assert_eq!(group_of(&rows(&all), "s-a"), SessionGroup::Mine);
    }

    #[test]
    fn a_task_child_is_a_subagent_at_any_depth() {
        let all = [
            seed("s-a", None, SessionOrigin::Operator),
            seed("s-child", Some("s-a"), SessionOrigin::Operator),
            seed("s-grandchild", Some("s-child"), SessionOrigin::Operator),
        ];
        let rows = rows(&all);
        assert_eq!(group_of(&rows, "s-child"), SessionGroup::Subagents);
        assert_eq!(group_of(&rows, "s-grandchild"), SessionGroup::Subagents);
        assert_eq!(group_of(&rows, "s-a"), SessionGroup::Mine);
    }

    #[test]
    fn the_review_queues_session_and_its_reviewers_are_one_group() {
        let queue = crate::gatekeeper_session_for_key("0123456789ab");
        let reviewer = format!("{queue}-sub-1791759365511364772");
        let all = [
            seed("s-a", None, SessionOrigin::Operator),
            seed(&queue, None, SessionOrigin::Queue),
            seed(&reviewer, Some(&queue), SessionOrigin::Operator),
            // A one-shot's leftover is a conversation of nobody's, not a reviewer's.
            seed("s-shot", None, SessionOrigin::OneShot),
        ];
        let rows = rows(&all);
        assert_eq!(group_of(&rows, &queue), SessionGroup::ReviewQueue);
        assert_eq!(
            group_of(&rows, &reviewer),
            SessionGroup::ReviewQueue,
            "a reviewer is the queue's work, not one of the operator's subagents"
        );
        assert_eq!(group_of(&rows, "s-shot"), SessionGroup::OneShot);
        assert_eq!(group_of(&rows, "s-a"), SessionGroup::Mine);
    }

    /// A reviewer parented straight on the operator's conversation - the layout a daemon
    /// from before the queue had a session of its own wrote. Its id is `s-gk-0` and its
    /// parent is `mine`, so the only marks are on its own row: the seat and the title.
    #[test]
    fn a_reviewer_parented_on_a_conversation_is_the_queues_by_its_own_row() {
        let brief = format!(
            "{} a subagent has finished work on a branch",
            crate::GATEKEEPER_TITLE_PREFIX
        );
        let all = [
            seed("s-mine", None, SessionOrigin::Operator),
            // The seat is the store's mark, and the one `harnessd` reads.
            seated(
                seed("s-gk-0", Some("s-mine"), SessionOrigin::Operator),
                crate::GATEKEEPER_SEAT,
            ),
            // The title is the mark a head has, whose list carries no seat at all.
            titled(
                seed("s-gk-1", Some("s-mine"), SessionOrigin::Operator),
                &brief,
            ),
            // And a plain task child of the same conversation is still a subagent.
            seed("s-task", Some("s-mine"), SessionOrigin::Operator),
        ];
        let rows = rows(&all);
        assert_eq!(
            group_of(&rows, "s-gk-0"),
            SessionGroup::ReviewQueue,
            "a reviewer's SEAT says what it is, wherever it is parented"
        );
        assert_eq!(
            group_of(&rows, "s-gk-1"),
            SessionGroup::ReviewQueue,
            "and so does the brief its title was cut from, which is all a head has"
        );
        assert_eq!(
            group_of(&rows, "s-task"),
            SessionGroup::Subagents,
            "the operator's own children are not swept up with the reviewers"
        );
        assert_eq!(group_of(&rows, "s-mine"), SessionGroup::Mine);
    }

    /// The fallback, for rows written before the column. The queue's id is derived from the
    /// workspace and is stable, so a row with no `origin` is still recognised - which is what
    /// makes this an upgrade rather than a flag day.
    #[test]
    fn a_queue_session_written_before_the_column_is_still_the_queue() {
        let queue = crate::gatekeeper_session_for_key("0123456789ab");
        let all = [seed(&queue, None, SessionOrigin::Operator)];
        assert_eq!(
            group_of(&rows(&all), &queue),
            SessionGroup::ReviewQueue,
            "the id convention is the fallback that keeps old rows out of *mine*"
        );
    }

    /// A brief as a children reader sees it: only the words that decide what a row is.
    fn brief(id: &str, parent: Option<&str>, origin: SessionOrigin, role: &str) -> SessionBrief {
        SessionBrief {
            session_id: id.into(),
            title: String::new(),
            created_ms: 0,
            status: crate::SessionStatus::default(),
            wiring: crate::SessionWiring::default(),
            live: false,
            stored_items: 0,
            parent_session_id: parent.map(str::to_string),
            context_tokens: None,
            context_cached: None,
            stored_end: None,
            nags_paused: None,
            waits_on_operator: 0,
            pending: Vec::new(),
            slug: String::new(),
            origin,
            moved_ms: 0,
            role: role.into(),
            shadow: None,
            forked_from: None,
        }
    }

    /// A session's children are the sessions it SPAWNED, and the harness's own agents hang off a
    /// parent edge without being anybody's child. A shadow in a subagents pane, or a reviewer in a
    /// session's list, is the defect this stops - and a `task` child with any seat is never one.
    #[test]
    fn a_child_is_what_a_session_spawned_and_never_one_of_the_harnesss_agents() {
        let queue = crate::gatekeeper_session_for_key("0123456789ab");
        let mine = "s-mine";
        // A shadow's record: the store's two words, its parent being the session it watches.
        let shadow = brief(
            "s-mine-shadow",
            Some(mine),
            SessionOrigin::Shadow,
            crate::SHADOW_SEAT,
        );
        assert!(
            shadow.is_daemon_helper(),
            "a shadow is a helper, not a session"
        );
        assert!(!shadow.is_child_of(mine), "and never this session's child");
        // A seat with no origin on it - the row a store written before the column holds.
        let seated_shadow = brief("s-x-shadow", Some(mine), SessionOrigin::Operator, "shadow");
        assert!(!seated_shadow.is_child_of(mine), "the seat alone is enough");
        // The review queue's own session, and a reviewer parented straight on a conversation.
        let reviewer = brief("s-gk-0", Some(mine), SessionOrigin::Operator, "gatekeeper");
        assert!(
            !reviewer.is_child_of(mine),
            "a reviewer is the queue's work"
        );
        let queue_session = brief(&queue, Some(mine), SessionOrigin::Queue, "");
        assert!(
            !queue_session.is_child_of(mine),
            "and so is the queue's session"
        );
        // A reviewer whose row carries no seat: the brief its title was cut from is the mark.
        let mut titled = brief("s-gk-1", Some(mine), SessionOrigin::Operator, "");
        titled.title = format!(
            "{} a subagent has finished work",
            crate::GATEKEEPER_TITLE_PREFIX
        );
        assert!(
            !titled.is_child_of(mine),
            "the title is the mark a head has"
        );
        // A real child, whatever seat the spawn gave it.
        for role in ["", "explore", "coder", "reviewer", "researcher"] {
            let child = brief("s-child", Some(mine), SessionOrigin::Operator, role);
            assert!(!child.is_daemon_helper(), "{role:?} is a child's own seat");
            assert!(child.is_child_of(mine), "{role:?} is this session's child");
        }
        assert!(
            !brief("s-child", Some("s-other"), SessionOrigin::Operator, "").is_child_of(mine),
            "the edge is the parent's, not any parent's"
        );
        assert!(
            !brief(mine, None, SessionOrigin::Operator, "").is_child_of(mine),
            "a session is not its own child"
        );
    }

    #[test]
    fn a_packages_conversation_is_grouped_apart_and_its_children_are_subagents() {
        let all = [
            seed("s-pkg", None, SessionOrigin::Package),
            seed("s-pkg-child", Some("s-pkg"), SessionOrigin::Operator),
        ];
        let rows = rows(&all);
        assert_eq!(group_of(&rows, "s-pkg"), SessionGroup::Packages);
        assert_eq!(
            group_of(&rows, "s-pkg-child"),
            SessionGroup::Subagents,
            "the parent edge wins: a child of a package's conversation is a subagent"
        );
    }

    /// A row the list does not hold is decided from what it says, and a chain that loops is not
    /// walked for ever.
    #[test]
    fn an_orphan_and_a_looping_chain_are_answered_rather_than_waited_on() {
        let all = [seed("s-orphan", Some("s-gone"), SessionOrigin::Operator)];
        assert_eq!(group_of(&rows(&all), "s-orphan"), SessionGroup::Subagents);

        let all = [
            seed("s-x", Some("s-y"), SessionOrigin::Operator),
            seed("s-y", Some("s-x"), SessionOrigin::Operator),
        ];
        assert_eq!(group_of(&rows(&all), "s-x"), SessionGroup::Subagents);
    }

    #[test]
    fn the_bridges_identity_is_the_packages_mark_and_nothing_else_is() {
        assert_eq!(
            SessionOrigin::of_opener("remote", MCP_IDENTITY),
            SessionOrigin::Package
        );
        assert_eq!(
            SessionOrigin::of_opener("tui", "dead"),
            SessionOrigin::Operator
        );
        // The head that asks a daemon to stop is `remote` too, and it is not a package.
        assert_eq!(
            SessionOrigin::of_opener("remote", "stop-force"),
            SessionOrigin::Operator
        );
    }

    #[test]
    fn every_origin_round_trips_through_the_stores_spelling() {
        for o in [
            SessionOrigin::Operator,
            SessionOrigin::Package,
            SessionOrigin::Queue,
            SessionOrigin::OneShot,
            SessionOrigin::Shadow,
        ] {
            assert_eq!(SessionOrigin::parse(o.as_str()), Some(o));
        }
        assert_eq!(SessionOrigin::parse("who knows"), None);
    }
}
