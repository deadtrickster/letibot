//! The limit notice: a move, park or return a usage limit caused, held above the composer until
//! the operator dismisses it. It reads the note `/notes` already holds, so `ctrl-n` and
//! `/notes dismiss N` take it down and the conversation gets no row of its own.

use super::*;
use rano::agent::status as facts;

impl App {
    /// The limit episode's notice, read off the shared trouble model: its newest line, which
    /// supersedes the older ones (still in `/notes`). A park, a lift or a return closes once a turn
    /// has ended after it.
    pub(crate) fn limit_notice(&self) -> Option<String> {
        let shown = self.trouble.line(letibot_sessionlog::notice::Line::Limit)?;
        // A dismissal is the note's own, by the key `ctrl-n` retires it under.
        let n = Note::Warned(letibot_sessionlog::view::Warned {
            code: shown.code.clone(),
            detail: shown.detail.clone(),
            ts: shown.at_ms,
        });
        if self.is_retired(&n) {
            return None;
        }
        match shown.code.as_str() {
            // The parked turn's own line says it, in local time.
            "limit_park" if self.turn_parked() => None,
            "limit_park" | "limit_resumed" | "limit_returned"
                if self.turn_ended_ts > shown.at_ms =>
            {
                None
            }
            _ => Some(shown.text.clone()),
        }
    }

    /// The turn in view is parked on a limit, and its own line says so.
    pub(crate) fn turn_parked(&self) -> bool {
        matches!(
            self.turn.as_ref().and_then(|t| t.state.as_ref()),
            Some(letibot_sessionlog::view::TurnState::Parked { .. })
        )
    }

    /// The limit notice as resident lines, in the warning register.
    pub(crate) fn limit_notice_line(&self, w: usize) -> Vec<String> {
        let Some(said) = self.limit_notice() else {
            return Vec::new();
        };
        let said = format!("{said} · ctrl-n dismisses");
        crate::ui::render::row_strings(&facts::warning(&said, w), self.cfg.palette())
    }
}
