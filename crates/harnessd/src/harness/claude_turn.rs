//! A turn under `--engine claude`: the turn's words go to the session's `claude -p` on stdin, and
//! what streams back becomes this session's rows and events. Claude Code runs the tools; the rows
//! and Stop stay letibot's.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use letibot_turn::{EventSink, FinishReason, SteeringSource, TurnEvent, TurnMetrics};

use super::*;
use crate::claude_engine::{Finish, Out, Proc, approval_line, claude_id, user_line};
use crate::harness::turns::CapturingSink;

/// One process per session, kept between turns: background agents and their completion turns
/// outlive the turn that started them.
fn procs() -> &'static Mutex<HashMap<String, Proc>> {
    static P: OnceLock<Mutex<HashMap<String, Proc>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

const POLL: Duration = Duration::from_millis(100);

/// Until approvals become cards, an ask is refused with this, and the model reads it.
const NO_CARDS_YET: &str = "this letibot build cannot show Claude Code's permission asks to the \
     operator yet, so the call was not run";

impl Harness {
    pub(crate) fn claude_rounds(&mut self) -> Result<Reply, HarnessError> {
        let prompt = trailing_words(self.items());
        if prompt.trim().is_empty() {
            return Err(HarnessError::Setup(
                "a Claude Code turn needs words to send".into(),
            ));
        }
        let session = self.cfg.session_id.clone();
        let mut all = procs().lock().unwrap_or_else(|e| e.into_inner());
        if !all.get_mut(&session).is_some_and(Proc::alive) {
            let id = claude_id(&session);
            let p = Proc::spawn(&self.cfg.workspace, &id, &self.cfg.claude_mode).map_err(|e| {
                HarnessError::Setup(format!("could not start `claude -p` for this session: {e}"))
            })?;
            all.insert(session.clone(), p);
        }
        let proc = all.get_mut(&session).expect("inserted above");
        proc.write(&user_line(&prompt))
            .map_err(|e| HarnessError::Setup(format!("claude stopped reading its input: {e}")))?;

        let began = Instant::now();
        let turn_id = format!("t-{}", letibot_transcript::mint_call_id());
        let mut sink = CapturingSink::new(self.hub.clone());
        sink.emit(TurnEvent::TurnStarted {
            turn_id: turn_id.clone(),
            model: "claude-code".into(),
            ledger_head: String::new(),
            began_ms: Some(letibot_sessionlog::event::now_ms()),
        });
        let mut steering = self.steering();
        let mut appended: Vec<TranscriptItem> = Vec::new();
        let mut answer = String::new();
        let mut calls = 0usize;
        let mut stopped = false;
        let finish = loop {
            match proc.lines.recv_timeout(POLL) {
                Ok(line) => {
                    let mut done = None;
                    for out in proc.mapper.line(&line) {
                        match out {
                            Out::Delta(target, text) => sink.emit(TurnEvent::Delta {
                                turn_id: turn_id.clone(),
                                target,
                                text,
                            }),
                            Out::Row(item) => {
                                if let TranscriptItem::Assistant {
                                    text, tool_calls, ..
                                } = &item
                                {
                                    for c in tool_calls {
                                        calls += 1;
                                        sink.emit(TurnEvent::ToolCallProposed {
                                            turn_id: turn_id.clone(),
                                            call_id: c.id.clone(),
                                            name: c.name.clone(),
                                            args_digest: String::new(),
                                            arguments: c.arguments.clone(),
                                        });
                                    }
                                    if !text.is_empty() {
                                        answer = text.clone();
                                    }
                                }
                                self.session.append_items(
                                    &self.engine,
                                    std::slice::from_ref(&item),
                                    &mut sink,
                                )?;
                                appended.push(item);
                            }
                            // Subagent rows become child rows in the next slice; the Agent call and
                            // its result are already the parent's rows.
                            Out::Child { .. } => {}
                            Out::Approval {
                                request_id, input, ..
                            } => {
                                self.hub
                                    .warn("claude_ask_refused", NO_CARDS_YET.to_string());
                                let _ = proc.write(&approval_line(
                                    &request_id,
                                    false,
                                    &input,
                                    NO_CARDS_YET,
                                ));
                            }
                            Out::Finished(f) => done = Some(f),
                        }
                    }
                    if let Some(f) = done {
                        break f;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    while let Some(m) = steering.try_next() {
                        if m.urgent && self.stopped.load(Ordering::SeqCst) {
                            if !stopped {
                                stopped = true;
                                let _ = proc.interrupt();
                            }
                        } else if !m.text.trim().is_empty() {
                            // stdin streaming: words said mid-turn are Claude Code's next turn.
                            let _ = proc.write(&user_line(&m.text));
                        }
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    all.remove(&session);
                    return Err(HarnessError::Setup(
                        "`claude -p` exited in the middle of the turn".into(),
                    ));
                }
            }
        };
        drop(all);
        self.reconcile(&mut sink, &appended);
        self.persist()?;
        let metrics = metrics_of(&turn_id, &finish, stopped, began);
        sink.emit(TurnEvent::TurnFinished {
            turn_id,
            finish_reason: metrics.finish_reason,
            proposed_calls: false,
            metrics: Box::new(metrics.clone()),
        });
        if finish.is_error && !stopped {
            self.hub.warn(
                "claude_turn_failed",
                format!("Claude Code ended the turn as `{}`", finish.subtype),
            );
        }
        Ok(Reply {
            text: if answer.is_empty() {
                finish.text
            } else {
                answer
            },
            metrics: vec![metrics],
            rounds: 1,
            tool_calls: calls,
            truncated: false,
        })
    }
}

/// The words this turn opened with: every user row after the last thing anyone else said.
fn trailing_words(items: &[TranscriptItem]) -> String {
    let start = items
        .iter()
        .rposition(|i| !matches!(i, TranscriptItem::User { .. }))
        .map_or(0, |i| i + 1);
    items[start..]
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => Some(
                parts
                    .iter()
                    .filter_map(|p| match p {
                        letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .filter(|t| !t.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Claude Code's own counts and cost. No ledger and no prefix check: neither means anything for a
/// prompt this daemon never builds.
fn metrics_of(turn_id: &str, f: &Finish, stopped: bool, began: Instant) -> TurnMetrics {
    let wall_ms = began.elapsed().as_millis() as u64;
    let prompt = f.input_tokens + f.cache_read + f.cache_write;
    TurnMetrics {
        turn_id: turn_id.to_string(),
        model: "claude-code".into(),
        dialect_template_sha: String::new(),
        ledger_head_sent: String::new(),
        prompt_tokens: prompt,
        cached_tokens: f.cache_read,
        predicted_tokens: f.output_tokens,
        prompt_tokens_server: prompt,
        prompt_processed: f.input_tokens + f.cache_write,
        finish_reason: if stopped || f.is_error {
            FinishReason::Aborted
        } else {
            FinishReason::Eos
        },
        prompt_ms: 0.0,
        predicted_ms: f.duration_ms as f64,
        draft_n: 0,
        draft_n_accepted: 0,
        id_slot: -1,
        n_busy_slots: None,
        prefix_check: letibot_turn::prefix::PrefixCheck::FirstTurn,
        cost: letibot_backend::TurnCost {
            meter: letibot_backend::Meter::Metered,
            prompt_tokens: prompt,
            cached_tokens: f.cache_read,
            generated_tokens: f.output_tokens,
            wall_ms,
            micros_usd: f.cost_usd.map(|c| (c * 1_000_000.0).round() as u64),
        },
        wall_ms,
        first_byte_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_transcript::{Speaker, UserPart};

    fn user(text: &str) -> TranscriptItem {
        TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![UserPart::Text { text: text.into() }],
        }
    }

    #[test]
    fn the_turns_words_are_the_user_rows_after_the_last_answer() {
        let items = vec![
            user("old question"),
            TranscriptItem::Assistant {
                text: "old answer".into(),
                tool_calls: vec![],
                truncated: false,
            },
            user("context row"),
            user("new question"),
        ];
        assert_eq!(trailing_words(&items), "context row\n\nnew question");
        assert_eq!(trailing_words(&[user("only")]), "only");
    }

    #[test]
    fn metrics_carry_claude_codes_counts_and_cost() {
        let f = Finish {
            subtype: "success".into(),
            input_tokens: 4,
            cache_read: 100,
            cache_write: 20,
            output_tokens: 7,
            cost_usd: Some(0.25),
            ..Default::default()
        };
        let m = metrics_of("t1", &f, false, Instant::now());
        assert_eq!(m.prompt_tokens, 124);
        assert_eq!(m.cached_tokens, 100);
        assert_eq!(m.predicted_tokens, 7);
        assert_eq!(m.cost.micros_usd, Some(250_000));
        assert_eq!(m.finish_reason, FinishReason::Eos);
        assert_eq!(
            metrics_of("t1", &f, true, Instant::now()).finish_reason,
            FinishReason::Aborted
        );
    }
}
