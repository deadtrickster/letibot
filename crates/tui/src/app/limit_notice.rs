//! The limit notice: a move, park or return a usage limit caused, held above the composer until
//! the operator dismisses it. It reads the note `/notes` already holds, so `ctrl-n` and
//! `/notes dismiss N` take it down and the conversation gets no row of its own.

use super::*;
use rano::agent::status as facts;

/// The warning codes that raise the limit notice: a session that moved models, parked, or came back.
pub(crate) const LIMIT_NOTICES: &[&str] = &[
    "model_fallback",
    "limit_park",
    "limit_resumed",
    "limit_returned",
];

impl App {
    /// The limit episode's notice: its newest note, which supersedes the older ones (still in
    /// `/notes`). A park, a lift or a return closes once a turn has ended after it.
    pub(crate) fn limit_notice(&self) -> Option<String> {
        let newest = self
            .notes
            .iter()
            .filter_map(|(_, n)| match n {
                Note::Warned(w)
                    if LIMIT_NOTICES.contains(&w.code.as_str()) && !self.is_retired(n) =>
                {
                    Some(w)
                }
                _ => None,
            })
            .next_back()?;
        match newest.code.as_str() {
            // The parked turn's own line says it, in local time.
            "limit_park" if self.turn_parked() => None,
            "limit_park" | "limit_resumed" | "limit_returned" if self.turn_ended_ts > newest.ts => {
                None
            }
            _ => Some(limit_words(&newest.code, &newest.detail)),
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

/// One line for a limit warning: `glm/glm-5.3 hit its limit (resets 07:15:00 UTC) - now on
/// deepseek/deepseek-flash`. The wording is the log's, not this head's: a chat head drawing the
/// same warning says the same sentence, so one event is never said two ways.
pub(crate) fn limit_words(code: &str, detail: &str) -> String {
    letibot_sessionlog::warning::limit_words(code, detail).text
}
