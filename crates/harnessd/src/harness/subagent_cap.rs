//! `/subagents`: how many subagents this session's tree runs at once, moved while it runs.
//!
//! The number is the session's row (`session.subagent_cap`) and the entry in the daemon's
//! allowance, and nothing else: `[subagents] max_running` in a `leticode.toml` stays the tree's
//! default and `daemon_max_running` stays the daemon's, which no verb here touches. A raise admits
//! the spawns already waiting, in the order they asked; a lowering leaves the running children
//! alone and stops the next spawn. The head sees the number in force as a settings row, and the
//! pane's Enter hands the verb back rather than growing a second writer.

use letibot_sessionlog::protocol::{SUBAGENT_CAP_KEY, SettingRow};

use crate::nag_pause::NagBy;
use crate::slash::{CapWant, SlashReply};

use super::Harness;

/// The cap as this session stands under it, and the counts around it - read in one breath, so a
/// report cannot show a number and a running count from two different moments.
struct InForce {
    /// The number a spawn of this tree is measured against.
    per_tree: usize,
    /// Whether `/subagents` set it, rather than `[subagents] max_running` deciding.
    own: bool,
    /// This tree's running children, the daemon's, and the spawns waiting for a place here.
    running: usize,
    daemon: usize,
    waiting: usize,
    /// The daemon's cap, which no verb here moves and the answer says so.
    daemon_cap: usize,
    /// Whether a `leticode.toml` says it at all, or the built-in default does.
    from_file: bool,
}

impl Harness {
    /// The address this session's tree is counted and capped under: the same one the runner admits
    /// through, so the verb and the next spawn cannot be looking at different trees.
    pub(crate) fn cap_tree(&self) -> usize {
        super::admission::tree_key(&self.tree_slots)
    }

    fn cap_read(&self) -> InForce {
        let limits = self.cfg.leticode.child_limits();
        let (running, daemon, waiting) = self.admission.snapshot(self.cap_tree());
        let own = self.admission.cap_of(self.cap_tree());
        InForce {
            per_tree: own.unwrap_or(limits.per_tree),
            own: own.is_some(),
            running,
            daemon,
            waiting,
            daemon_cap: limits.per_daemon,
            from_file: self.cfg.leticode.subagents.max_running.is_some(),
        }
    }

    /// Where the number in force came from, in the words the settings pane draws.
    fn cap_source(&self, f: &InForce) -> String {
        if f.own {
            "this session's `/subagents`".into()
        } else if f.from_file {
            "leticode.toml [subagents] max_running".into()
        } else {
            format!(
                "the built-in default ({})",
                crate::leticode_config::DEFAULT_MAX_RUNNING
            )
        }
    }

    /// The row the config pane draws: the number in force, whose it is, and the verb that moves it.
    pub(crate) fn cap_row(&self) -> SettingRow {
        let f = self.cap_read();
        SettingRow {
            key: SUBAGENT_CAP_KEY.into(),
            value: f.per_tree.to_string(),
            source: self.cap_source(&f),
            editable: "`/subagents N` caps this session's tree now; `/subagents default` puts \
                       the config's number back (children already running keep their places)"
                .into(),
            choices: Vec::new(),
            tools: Vec::new(),
        }
    }

    /// `/subagents`, `/subagents N`, `/subagents default` on this session's tree.
    ///
    /// The operator's verb, and refused by name to anybody else: the cap is what a session spends
    /// the machine on, and a model raising its own would be a limit that decides its own case. The
    /// row is written BEFORE the live allowance moves, so a number the store refused is not in force
    /// until the process ends - the same order the subagents' model choice keeps.
    pub(crate) fn subagents_cap_verb(&mut self, want: CapWant, by: NagBy) -> SlashReply {
        if by != NagBy::Operator {
            return SlashReply {
                lines: vec![format!(
                    "`/subagents` is the operator's verb: {why} cannot move how many subagents \
                     this session runs at once. Ask the operator, or run `/subagents` from a head \
                     to see the number in force.",
                    why = by.words()
                )],
                ok: false,
            };
        }
        let before = self.cap_read();
        let (cap, setting) = match want {
            CapWant::Report => {
                let mut lines = vec![format!(
                    "{} of {} running in this session's tree ({} of {} in this daemon): {}",
                    before.running,
                    before.per_tree,
                    before.daemon,
                    before.daemon_cap,
                    self.cap_source(&before),
                )];
                if before.waiting > 0 {
                    lines.push(format!(
                        "{} spawn(s) are waiting for a place, and take it in the order they asked.",
                        before.waiting
                    ));
                }
                lines.push(
                    "`/subagents N` moves the number now, for this session's tree; `/subagents \
                     default` puts the config's back."
                        .into(),
                );
                return SlashReply { lines, ok: true };
            }
            CapWant::Set(n) => (Some(n), true),
            CapWant::Default => (None, false),
        };
        // The number this verb moves is the whole TREE's (`cap_tree`), so the row is the tree's too:
        // typed at a child, a child's own row would be read back on the child's reopen and fight the
        // root's, and the restart the number is kept for reads `open_tree(fresh, root_row)` first.
        // The root is the session whose cap this is - `grants::tree_root` walks the same chain the
        // open does.
        let root = match &self.store {
            Some(store) => crate::grants::tree_root(
                store,
                &self.cfg.session_id,
                self.cfg.parent_session_id.as_deref(),
            ),
            None => self.cfg.session_id.clone(),
        };
        // The durable half first: a number the row refused is a number a restart would lose, so it
        // is not adopted at all rather than adopted until the process ends.
        if let Some(store) = &self.store
            && let Err(e) = store.set_subagent_cap(&root, cap)
        {
            return SlashReply {
                lines: vec![format!(
                    "this tree's subagent cap was not changed: the number could not be written to \
                     the session row ({e}), and the number in force is still {}.",
                    before.per_tree
                )],
                ok: false,
            };
        }
        self.admission.set_cap(self.cap_tree(), cap);
        let after = self.cap_read();
        self.publish_settings_quietly();
        let mut lines = Vec::new();
        if setting {
            let move_of = match after.per_tree.cmp(&before.per_tree) {
                std::cmp::Ordering::Greater => format!(
                    "{} more place(s): the {} waiting spawn(s) start within a beat of each other",
                    after.per_tree - before.per_tree,
                    before.waiting
                ),
                std::cmp::Ordering::Less => format!(
                    "the {} children already running keep their places, and the next spawn waits",
                    before.running
                ),
                std::cmp::Ordering::Equal => "the number is where it was".into(),
            };
            lines.push(format!(
                "this session's tree runs {} subagents at once now ({} before): {move_of}.",
                after.per_tree, before.per_tree
            ));
        } else {
            lines.push(format!(
                "this session's own cap is gone; `[subagents] max_running` is in force again at {}. \
                 The children already running keep their places.",
                after.per_tree
            ));
        }
        lines.push(if self.store.is_some() {
            format!(
                "The number is the tree's row ({root}), so a restart brings it back with the session \
                 that owns the tree. `[subagents] daemon_max_running` ({}) is the daemon's cap and is \
                 not moved.",
                after.daemon_cap
            )
        } else {
            "This session has no store row of its own, so the number lasts until the daemon stops. \
             The daemon's cap is not moved."
                .into()
        });
        SlashReply { lines, ok: true }
    }
}
