//! `/priority`: which of the box's server queues this session's model requests claim.
//!
//! `auto` is the rule: the front queue while a head says a person is looking at this session, the
//! batch queue otherwise (`crate::waiting`). `/priority interactive|background` is the operator's
//! own word over that reading - said for exactly the times the reading is not what they want - and
//! `auto` gives the reading back. The word is the session's row (`session.priority_set`, v75); the
//! live copy sits in `PersonWaiting` so the next request sees it without a store read. A head gets
//! both halves as settings rows: what is set, and what the next request claims.

use letibot_sessionlog::protocol::{PRIORITY_EFFECTIVE_KEY, PRIORITY_KEY, SettingRow};

use crate::nag_pause::NagBy;
use crate::slash::{PriorityVerb, SlashReply};
use crate::waiting::PrioritySet;

use super::Harness;

impl Harness {
    /// The settings row a head draws the setting from: `auto` unless the operator said otherwise.
    pub(crate) fn priority_row(&self) -> SettingRow {
        SettingRow {
            key: PRIORITY_KEY.into(),
            value: self.waiting.priority().word().into(),
            source: "this session's row".into(),
            editable: "`/priority interactive|background|auto` says which of the box's server \
                       queues this session's model requests claim"
                .into(),
            choices: vec!["auto".into(), "interactive".into(), "background".into()],
            tools: Vec::new(),
        }
    }

    /// The settings row that says what this session's NEXT request claims, which under `auto` is
    /// the reading of who is looking rather than a setting. Read-only: it moves when a window is
    /// focused, and a head that draws it draws the fact, not the rule.
    pub(crate) fn priority_effective_row(&self) -> SettingRow {
        SettingRow {
            key: PRIORITY_EFFECTIVE_KEY.into(),
            value: self.waiting.effective().word().into(),
            source: "this session's setting and who is looking at it".into(),
            editable: String::new(),
            choices: vec!["interactive".into(), "batch".into()],
            tools: Vec::new(),
        }
    }

    /// `/priority [interactive|background|auto]`. Only the operator's line reaches it, as
    /// `/remote-control` does: which queue this session's work joins is theirs to decide, and a
    /// model that could put itself in the front queue would always do so.
    pub(crate) fn priority_verb(&mut self, want: PriorityVerb, by: NagBy) -> SlashReply {
        if by != NagBy::Operator {
            return SlashReply {
                lines: vec![format!(
                    "`/priority` is the operator's verb: {} cannot say which queue this session's \
                     requests join. Ask the operator, or run `/priority` from a head to see what \
                     the next one claims.",
                    by.words()
                )],
                ok: false,
            };
        }
        let current = self.waiting.priority();
        let next = match want {
            PriorityVerb::Status => return self.priority_status(),
            PriorityVerb::Interactive => PrioritySet::Interactive,
            PriorityVerb::Background => PrioritySet::Background,
            PriorityVerb::Auto => PrioritySet::Auto,
        };
        // The record first: a word that cannot be written is not said, because a setting that
        // lasts one daemon's life is a surprise on the next one.
        if let Some(store) = &self.store
            && let Err(e) = store.set_priority_set(
                &self.cfg.session_id,
                (next != PrioritySet::Auto).then(|| next.word()),
            )
        {
            return SlashReply {
                lines: vec![format!(
                    "priority was not changed: the session row could not be written ({e}); it is \
                     still {}",
                    current.word()
                )],
                ok: false,
            };
        }
        self.waiting.set_priority(next);
        // Quietly, as `/remote-control` does: this verb answers while a turn is running, and a
        // republish that polls a door would spend a provider request on a row the head only draws.
        self.publish_settings_quietly();
        SlashReply {
            lines: vec![format!(
                "priority: {} — {}",
                next.word(),
                match next {
                    PrioritySet::Auto =>
                        "the rule: the front queue while a person is looking at \
                                          this session, the batch queue otherwise",
                    PrioritySet::Interactive =>
                        "every request this session makes claims the \
                                                 front queue, a summary included; `/priority \
                                                 auto` gives the reading back",
                    PrioritySet::Background =>
                        "every request claims the batch queue, however \
                                                watched the session is; `/priority auto` gives \
                                                the reading back",
                }
            )],
            ok: true,
        }
    }

    /// What the next request claims and why - the two facts a person asking has to be told apart,
    /// since `auto` makes the answer change when they focus the window.
    fn priority_status(&self) -> SlashReply {
        let set = self.waiting.priority();
        let effective = self.waiting.effective();
        SlashReply {
            lines: vec![format!(
                "priority: {} — next request: {} — {}",
                set.word(),
                effective.word(),
                match set {
                    PrioritySet::Auto
                        if effective == letibot_provider::priority::Priority::Interactive =>
                        "a head says a person is looking at this session (or one did within two \
                         minutes)",
                    PrioritySet::Auto =>
                        "no head says a person is looking at it: no window, or one that said it \
                         lost focus more than two minutes ago",
                    PrioritySet::Interactive | PrioritySet::Background => {
                        "the operator's word, which outranks who is looking; `/priority auto` \
                         gives the reading back"
                    }
                }
            )],
            ok: true,
        }
    }
}
