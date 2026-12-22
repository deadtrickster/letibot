//! WHO is stopping a session, as the door that asked knew it.
//!
//! One value with one job: it rides the act from the door that took it to the row it is written on,
//! so nothing later has to infer an actor. It travels two ways - [`crate::hub::CommandKind::Interrupt`]
//! into a running or between-turns session, and [`crate::registry::Work::Close`] into a session being
//! let go of - and both are read by the daemon at the far end.
//!
//! # Why it is not read off the request id
//!
//! It used to be. A head's client-request id was assumed to be `"<head kind>-<n>"`, so the prefix
//! named the door and a `tui`/`remote` prefix meant a person. It is not: [`crate::client::Client`]
//! mints `"{head_id}-{n}"` and the hub mints the head id as `h<n>`, so every id a real head sends is
//! `h1-7`. Every person's interrupt therefore read as a door that said nobody - and a slot's memory
//! of a stop, and a child's kind, were the other two guesses the same defect was made of.
//!
//! The door is the only place that knows: this connection's [`Role`] was decided at ATTACH and never
//! read off a frame, and the daemon's own doors know which of them is acting.

use crate::peer::Role;

/// Who is stopping a session. The daemon's own [`crate::hub::CommandKind::Interrupt`] and
/// [`crate::registry::Work::Close`] carry one, and the daemon writes it beside the child whose stop
/// it caused.
///
/// The values are the store's: the same fact is written in `subagent_run.stopped_by` as one of the
/// words `letibot_tools::builtins::task::StopBy` spells, and the two are converted in ONE place in
/// the harness, which is the only crate that can see both. Nothing here is a guess about who was
/// standing at a door: only a door fills it in.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StopCause {
    /// A person, at one of the operator's own heads.
    Person,
    /// The session's own parent: a parent's `job_kill`, or a parent's turn ending and its children
    /// going with it.
    Parent,
    /// A session above the parent's, carrying that session's handle when the door had one.
    Ancestor(String),
    /// The daemon closed the session for a reason of its own - the idle reaper.
    DaemonClose,
    /// The daemon is going away: a stop, a restart, or the launcher interrupting every turn before
    /// its SIGTERM. Nothing anybody asked for, so what it stops stays resumable.
    DaemonStop,
    /// The daemon reaped the VM a child was working in.
    DaemonVmReap,
    /// The session's own turn ended over a job of its own that was killed under it. Not a door: the
    /// child's ending, carried here because one value with one meaning is easier to follow than a
    /// cause that is a stop at some doors and an ending at others.
    JobsKilled,
    /// A door that did not say who acted: a head whose connection is not the operator's. Final, and
    /// said as nobody, rather than filed as a person's act nobody took. The DEFAULT, because it is
    /// the one value that invents no actor: a reader of a taken interrupt that had no cause at all
    /// gets this, and it refuses a resume the way a person's would.
    #[default]
    Unsaid,
}

impl StopCause {
    /// The cause an interrupt or a close arriving over a head carries: the socket's [`Role`] says
    /// whether this connection is the operator's at all, and WHOSE keyboard is at it is the head's
    /// kind - see [`a_persons_head`]. The one place a connection becomes an actor (R535's rule,
    /// which the daemon's `!` lines and its mode consent already read: a bridge's head is a seat,
    /// not a person).
    pub fn at_a_head(role: Role, kind: &str) -> StopCause {
        if role.is_operator() && a_persons_head(kind) {
            StopCause::Person
        } else {
            StopCause::Unsaid
        }
    }
}

/// Whether a head of this KIND is a person at a keyboard: the terminal's head and their editor's
/// agent, and nothing else. THE one list (R486/R535) - a seat's program types as the operator on
/// the socket, so its `!` line, its mode consent and a stop it sends are nobody's act rather than a
/// person's. Spelled in this crate so the door that decides a `StopCause` and the daemon that
/// decides `Voice::a_person_typed` cannot drift apart.
pub fn a_persons_head(kind: &str) -> bool {
    matches!(kind.trim(), "tui" | "acp")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A head's stop is a person's only from a person's own head, on the operator's own socket: the
    /// terminal and the editors' agent are a keyboard, a bridge (`remote`), an editor's head and a
    /// program are not - R535's rule, and the reason an unsaid stop is FINAL rather than a guess.
    #[test]
    fn only_a_persons_own_head_on_the_operators_socket_makes_a_stop_a_persons() {
        for kind in ["tui", "acp", " tui "] {
            assert_eq!(
                StopCause::at_a_head(Role::Operator, kind),
                StopCause::Person
            );
            assert_eq!(StopCause::at_a_head(Role::Peer, kind), StopCause::Unsaid);
        }
        for kind in ["remote", "editor", "flowy", "letibot-mcp", ""] {
            assert_eq!(
                StopCause::at_a_head(Role::Operator, kind),
                StopCause::Unsaid
            );
            assert_eq!(StopCause::at_a_head(Role::Peer, kind), StopCause::Unsaid);
        }
        assert!(a_persons_head("tui"));
        assert!(!a_persons_head("remote"));
    }

    /// The chat head is a person waiting on an answer and nobody's hand on a stop: this list stays
    /// the terminal's and the editor's. Added here, an Esc-Esc over a chat window would end the
    /// work under the session.
    #[test]
    fn the_chat_head_waits_for_an_answer_and_is_nobodys_hand_on_a_stop() {
        assert!(!a_persons_head(crate::peer::CHAT_HEAD_KIND));
        assert_eq!(
            StopCause::at_a_head(Role::Operator, crate::peer::CHAT_HEAD_KIND),
            StopCause::Unsaid
        );
        assert_eq!(
            StopCause::at_a_head(Role::Peer, crate::peer::CHAT_HEAD_KIND),
            StopCause::Unsaid
        );
    }
}
