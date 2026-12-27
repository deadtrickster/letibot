//! Whether a door's window can hold the prompt head and leave room to work. The head is the one
//! part of a prompt no fold makes smaller, so a door that fails this is refused before a request.

use super::*;

impl Harness {
    /// Why a `window`-token door is refused, or `None` when it holds the head and the budget, when
    /// nobody knows the window, or when Claude Code keeps the context.
    pub(crate) fn window_refuses_the_head(
        &self,
        door: &str,
        window: Option<u64>,
    ) -> Option<String> {
        let window = window?;
        if self.context_is_claudes() {
            return None;
        }
        let head = self.head_tokens();
        let room = self.cfg.leticode.min_work_tokens();
        (head.saturating_add(room) > window).then(|| {
            format!(
                "{door}'s window is {window} tokens, and this session's prompt head (system \
                 prompt, tool schemas, project instructions and notes) holds about {head} before \
                 the first message. That leaves {} of the {room} tokens a session needs to work \
                 in. Name a model with a window of at least {}, or lower `[sessions] \
                 min_work_tokens` in leticode.toml",
                window.saturating_sub(head),
                head.saturating_add(room),
            )
        })
    }

    /// The refusal of a child's first turn: a session started for another one, with nothing in its
    /// conversation yet. The operator's own session runs in what room it has.
    pub(crate) fn refuse_a_start_with_no_room(&self) -> Result<(), HarnessError> {
        let started_for_another = self.cfg.parent_session_id.is_some()
            || self.cfg.parent_seat.is_some()
            || self.cfg.session_origin == letibot_sessionlog::origin::SessionOrigin::Package;
        let fresh = !self
            .session
            .items
            .iter()
            .any(|i| matches!(i, TranscriptItem::User { .. }));
        if !(started_for_another && fresh) {
            return Ok(());
        }
        match self.window_refuses_the_head(&self.model_name(), self.cfg.context_window) {
            Some(why) => Err(HarnessError::Setup(format!(
                "not started, and nothing was sent: {why}."
            ))),
            None => Ok(()),
        }
    }

    /// The refusal of a move onto `door`, for the switches to ask before anything changes.
    pub(crate) fn refuse_a_move_with_no_room(
        &self,
        door: &str,
        window: Option<u64>,
    ) -> Result<(), HarnessError> {
        match self.window_refuses_the_head(door, window) {
            Some(why) => Err(HarnessError::Setup(format!(
                "not switched: {why}. This session stays on {}.",
                self.model_name()
            ))),
            None => Ok(()),
        }
    }
}
