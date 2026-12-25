//! Streamed text between the wire and the pane: paced for a person, raw for everyone else.
//! See [`crate::stream_pace`]. Display only: the store and the model see the stream as it came.

use super::*;
use crate::stream_pace::{Channel, Pacer};
use letibot_sessionlog::event::{DeltaTarget, SessionEvent};
use letibot_sessionlog::protocol::ServerFrame;

impl App {
    /// Whether this head paces the session it shows. Only a person's own conversation: a child,
    /// a package's or the queue's session, and one set to `background`, are drawn as they arrive.
    pub(crate) fn pacing(&self) -> bool {
        if !self.stream_smoothing {
            return false;
        }
        if self.priority_word.as_deref() == Some("background") {
            return false;
        }
        match self
            .sessions
            .iter()
            .find(|s| s.session_id == self.session_id)
        {
            Some(s) => {
                s.parent_session_id.is_none()
                    && s.origin == letibot_sessionlog::origin::SessionOrigin::Operator
            }
            None => true,
        }
    }

    /// Model text for the pane, already sanitised and already known to be this round's.
    pub(crate) fn stream_in(&mut self, target: DeltaTarget, text: &str) {
        let channel = match target {
            DeltaTarget::Text => Channel::Text,
            DeltaTarget::Reasoning => Channel::Reasoning,
            DeltaTarget::ToolCall => unreachable!("a call's markup is never paced"),
        };
        if !self.pacing() {
            self.show_stream(vec![(channel, text.to_string())]);
            return;
        }
        let out = self.pace.push(self.now_ms, channel, text);
        self.show_stream(out);
    }

    /// Everything held goes to the pane now.
    pub(crate) fn flush_stream(&mut self) {
        if !self.pace.is_empty() {
            let out = self.pace.flush();
            self.show_stream(out);
        }
    }

    /// A new round: its first piece is shown at once, like the first of the turn.
    pub(crate) fn reset_stream(&mut self) {
        self.flush_stream();
        self.pace = Pacer::new();
    }

    /// The share of the held text that is due by the head's clock. Called once a tick.
    pub(crate) fn pump_stream(&mut self) {
        if self.pace.is_empty() {
            return;
        }
        let out = self.pace.release(self.now_ms);
        self.show_stream(out);
    }

    /// How soon the loop has to come back to release held text, or `None` at the usual pace.
    pub fn stream_wait(&self) -> Option<std::time::Duration> {
        self.pace
            .wait_ms(self.now_ms)
            .map(std::time::Duration::from_millis)
    }

    /// Whether text is held back from the screen.
    pub(crate) fn stream_held(&self) -> bool {
        !self.pace.is_empty()
    }

    fn show_stream(&mut self, out: Vec<(Channel, String)>) {
        let Some(t) = self.turn.as_mut() else {
            return;
        };
        for (c, s) in out {
            match c {
                Channel::Text => t.text.push(&s),
                Channel::Reasoning => t.reasoning.push(&s),
            }
        }
    }
}

/// Frames that may pass held text without drawing it first: they touch neither the pane's text
/// nor the rows after it. Anything else flushes, so the screen never shows a later fact before
/// the text that came before it.
pub(crate) fn passes_held_text(frame: &ServerFrame) -> bool {
    let ServerFrame::Event(env) = frame else {
        return false;
    };
    matches!(
        env.event,
        SessionEvent::Delta {
            target: DeltaTarget::Text | DeltaTarget::Reasoning,
            ..
        } | SessionEvent::TokensGenerated { .. }
            | SessionEvent::PromptProgress { .. }
            | SessionEvent::DoorQueue { .. }
            | SessionEvent::FirstByte { .. }
            | SessionEvent::HeldResults { .. }
            | SessionEvent::Filling { .. }
            | SessionEvent::CompactionProgress { .. }
    )
}
