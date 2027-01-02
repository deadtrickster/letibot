//! WHO is stopping a session, as the door that asked knew it: the value rides the act from that
//! door to the row it is written on, so nothing later has to infer an actor. No request id says
//! it - `h1-7` names no door - so the connection's [`Role`], decided at ATTACH, is what does.

use crate::peer::Role;

/// Who is stopping a session: the daemon's own [`crate::hub::CommandKind::Interrupt`] and
/// [`crate::registry::Work::Close`] carry one and write it beside the child whose stop it caused.
/// Only a door fills it in; the words match the store's `subagent_run.stopped_by` spellings.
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
    /// A door that did not say who acted: a head whose connection is not the operator's. Final,
    /// and said as nobody, not filed as a person's act nobody took. The DEFAULT: it invents no
    /// actor, so a taken interrupt with no cause at all reads as this and refuses a resume.
    #[default]
    Unsaid,
}

impl StopCause {
    /// The cause an interrupt or a close arriving over a head carries: the socket's [`Role`] says
    /// whether this connection is the operator's at all, and the head's kind says whose keyboard
    /// is at it - see [`a_persons_head`]. The one place a connection becomes an actor.
    pub fn at_a_head(role: Role, kind: &str) -> StopCause {
        if role.is_operator() && a_persons_head(kind) {
            StopCause::Person
        } else {
            StopCause::Unsaid
        }
    }
}

/// Whether a head of this KIND is a person at a keyboard: the terminal's head and their editor's
/// agent, and nothing else. THE one list: a seat's program types as the operator on the socket,
/// so its stop is nobody's act; this crate holds it so the door and `Voice::a_person_typed` match.
pub fn a_persons_head(kind: &str) -> bool {
    matches!(kind.trim(), "tui" | "acp")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A head's stop is a person's only from a person's own head, on the operator's own socket: the
    /// terminal and the editors' agent are a keyboard, a bridge (`remote`), an editor's head and a
    /// program are not - the reason an unsaid stop is FINAL rather than a guess.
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
