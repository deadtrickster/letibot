//! The daemon's half of answering the operator's own command: who holds the run's input and
//! how a line gets into it. [`letibot_sessionlog::PromptDriver`] is the seam and
//! [`Prompts`] implements it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::{PromptDriver, PromptReading, SessionEvent};
use letibot_tools::exec::Stdin;

/// One operator command, in flight.
struct Run {
    /// The job's handle, as `job_list` spells it. The key that ties the three reports together.
    job: String,
    /// The command as the operator typed it, verbatim. Carried on the card because the daemon
    /// cannot know which process in a pipeline asked - `sudo apt install mc` is three programs and
    /// the question is the third one's - so the card names the one thing that is certain.
    command: String,
    /// The way in: a handle on the run's input, cloned out of the job.
    stdin: Stdin,
    /// The card that is up for this run, if any. `None` between the run starting and the first
    /// question, and again after one is answered.
    req: Option<String>,
    /// Whether the daemon has already said it cannot tell whether this run is waiting. Once per
    /// run: the condition holds as long as the run does, and a sentence per beat is a sentence
    /// nobody reads.
    unreadable_said: bool,
    /// A head asked for this run to stop and the ask was taken up: the interrupt character is down
    /// its terminal and its wait loop owes the rest. A second ask is answered, not sent again.
    interrupting: bool,
}

/// See the module header.
pub struct Prompts {
    /// The session this driver is for, and the check in [`PromptDriver::send`].
    session: String,
    /// Where a card is raised and a settlement recorded. The hub is the session's own, so a
    /// `PromptRequested` reaches every head attached to this session and no other.
    hub: Arc<Hub>,
    /// The one run, or `None` when nothing of the operator's is in flight.
    inner: Mutex<Option<Run>>,
    /// Mints request ids. Per driver and not per daemon: an id is only ever compared against one
    /// run's own open card, and a daemon-wide counter would make two sessions' ids look related.
    next: AtomicU64,
}

impl Prompts {
    /// A driver for one session. Called by the session's own harness at open - the half that owns
    /// the exec host, and so the half that has the handle.
    pub fn new(session: &str, hub: Arc<Hub>) -> Arc<Prompts> {
        Arc::new(Prompts {
            session: session.to_string(),
            hub,
            inner: Mutex::new(None),
            next: AtomicU64::new(0),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Run>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The operator's own command has started, and it has a stdin: what makes `!send` work when no
    /// card is ever raised. It is also the one word a head gets that its echoed line is a command
    /// in flight, whose rows land at the settle - minutes later, for a long one.
    pub fn opened(&self, job: &str, command: &str, stdin: Stdin) {
        let stale = {
            let mut g = self.lock();
            g.take().and_then(|r| r.req)
        };
        if let Some(req_id) = stale {
            self.hub.publish(SessionEvent::PromptSettled {
                req_id,
                sent: false,
                by: "a new command started".to_string(),
            });
        }
        *self.lock() = Some(Run {
            job: job.to_string(),
            command: command.to_string(),
            stdin,
            req: None,
            unreadable_said: false,
            interrupting: false,
        });
        self.hub.publish(SessionEvent::OperatorShellStarted {
            job: job.to_string(),
            command: command.to_string(),
        });
    }

    /// Mint a request and publish the card - the one place a card is raised, so the
    /// reading-backed card and the offer cannot drift apart in what they carry. `reading` is
    /// which of the two facts the card is raised on
    fn offer(&self, job: &str, question: Option<&str>, reading: PromptReading) {
        let (req_id, command) = {
            let mut g = self.lock();
            let Some(run) = g.as_mut() else {
                // A question about a run this daemon never saw start. Nothing to raise a card
                // *for*: the card's answer has to have somewhere to go.
                return;
            };
            if run.job != job || run.req.is_some() {
                return;
            }
            let id = format!(
                "prompt-{}-{}",
                self.session,
                self.next.fetch_add(1, Ordering::Relaxed) + 1
            );
            run.req = Some(id.clone());
            (id, run.command.clone())
        };
        self.hub.publish(SessionEvent::PromptRequested {
            req_id,
            job: job.to_string(),
            command,
            question: question.map(str::to_string),
            reading,
        });
    }

    /// The run looks like it is waiting for an answer, by `letibot_tools::exec::ask`'s reading
    /// of the process - never of its words. `question` is the last line the program wrote
    /// carried to be shown
    pub fn asking(&self, job: &str, question: Option<&str>) {
        self.offer(job, question, PromptReading::Blocked);
    }

    /// This daemon cannot tell whether the run is waiting for a line, and it says so. No card:
    /// a card owns the head's keyboard for as long as the run lasts, and `! sudo` for two minutes
    /// was two minutes of a head that took no key. The sentence names the way in.
    pub fn unreadable(&self, job: &str, quiet: bool) {
        let command = {
            let mut g = self.lock();
            let Some(run) = g.as_mut() else {
                // A report about a run this daemon never saw start, or one that has ended.
                // There is nothing to name and nobody to tell.
                return;
            };
            if run.job != job || run.unreadable_said {
                return;
            }
            run.unreadable_said = true;
            run.command.clone()
        };
        // The two facts, in two sentences: a run that has been quiet may be waiting, and a run
        // that is still writing is either working or blocked with something drawing. Everything
        // after the first clause is true of both and is said once.
        let lead = if quiet {
            format!(
                "`{command}` has been quiet for a beat and this daemon cannot tell whether it is \
                 waiting for a line"
            )
        } else {
            format!(
                "`{command}` is still writing output and this daemon cannot tell whether it is \
                 waiting for a line"
            )
        };
        let working = if quiet {
            ""
        } else {
            " It is working, or it is blocked with something still drawing: from here those are \
             the same picture, and none of the command's own output reaches you until it ends."
        };
        self.hub.warn(
            "operator_run_unreadable",
            format!(
                "{lead}: one of its processes belongs to another user, so `/proc` refuses for \
                 it.{working} If it is waiting — `sudo` reaching `apt`'s `Continue? [Y/n]` is the \
                 case this was measured on — the way in is `!send <line>`, which needs no card. \
                 Until the command ends it keeps a thread of its own; the rest of the daemon \
                 runs on, and another `!` line of yours waits for this one rather than \
                 overlapping it."
            ),
        );
    }

    /// The run is over. The card comes down, and the handle is forgotten. `sent: false` with a
    /// sentence in `by` rather than an identity
    pub fn ended(&self, job: &str) {
        let settled = {
            let mut g = self.lock();
            match g.as_ref() {
                Some(run) if run.job == job => {
                    let req = run.req.clone();
                    *g = None;
                    req
                }
                // A report about a job that is not the run in flight: an old run's `Ended` arriving after
                // a new one started, or a job this daemon never tracked. Doing nothing is right in both
                // cases, and taking the run anyway would clear a live handle on a stale message.
                _ => None,
            }
        };
        if let Some(req_id) = settled {
            self.hub.publish(SessionEvent::PromptSettled {
                req_id,
                sent: false,
                by: "the command ended".to_string(),
            });
        }
    }
}

/// The half of stopping the operator's own run that runs on the thread which read the head's
/// frame: what is done at once, and what is left to the run's own wait loop. A value the tests
/// read, since the hub's channel is the loop's to take and the loop is not in a unit test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Interrupted {
    /// The interrupt character went down the run's terminal, and the loop has the request.
    Terminal,
    /// The run has no terminal (a pipe), so the request is the loop's SIGINT alone.
    SignalledByTheLoop,
    /// The run's input is already closed: the request is recorded, and the loop's SIGINT and grace
    /// are all there is.
    InputGone,
    /// A head asked before this ask, and that one was taken up: nothing was sent twice.
    Already,
}

impl Prompts {
    /// A head's Esc on the operator's own run. `job` names the run it was aimed at, or is empty for
    /// whatever is in flight; a name that is not the run in flight is refused, so an Esc that aimed
    /// at a run which has ended cannot stop the next one. The request is RECORDED before anything is
    /// written, so a run that ends on the interrupt character finds it when its wait loop wakes;
    /// then the character goes down the run's terminal - Ctrl+C as the person would have pressed it,
    /// and the one signal that reaches a `! sudo`'s root processes. The loop owes the SIGINT to the
    /// cgroup, the grace and the SIGKILL, and the run's rows say how it ended. A password card this
    /// run raised is settled here: its asker is about to die with the run.
    pub fn interrupt(&self, job: &str) -> Result<Interrupted, String> {
        let (command, stdin, job, again) = {
            let mut g = self.lock();
            let Some(run) = g.as_mut() else {
                return Err(
                    "no command of yours is running in this session, so there was nothing to \
                     stop. A `!` line starts one; Esc stops it while it runs."
                        .into(),
                );
            };
            if !job.is_empty() && run.job != job {
                return Err(format!(
                    "`{job}` is not the command in flight - it had ended - and `{}` is; nothing \
                     was stopped, since the Esc was not aimed at it",
                    run.command
                ));
            }
            let again = run.interrupting;
            run.interrupting = true;
            (
                run.command.clone(),
                run.stdin.clone(),
                run.job.clone(),
                again,
            )
        };
        if again {
            return Ok(Interrupted::Already);
        }
        self.hub.request_run_interrupt(&job);
        let taken = match stdin.interrupt() {
            Ok(true) => Interrupted::Terminal,
            Ok(false) => Interrupted::SignalledByTheLoop,
            Err(_) => Interrupted::InputGone,
        };
        self.hub
            .settle_secrets_of(&command, "the command was stopped");
        Ok(taken)
    }
}

impl PromptDriver for Prompts {
    /// Write one line to this session's own running command. See the trait for the two shapes of
    /// `req` and for why nothing here may block.
    fn send(
        &self,
        session_id: &str,
        req: Option<&str>,
        line: &str,
    ) -> Result<Option<String>, String> {
        // The lookup was by session id; this is the assertion that it was the right one.
        if session_id != self.session {
            return Err(format!(
                "this driver writes to session `{}` and was called for `{session_id}`",
                self.session
            ));
        }
        // The lock is released before the write
        let (stdin, settled) = {
            let g = self.lock();
            let Some(run) = g.as_ref() else {
                return Err(
                    "no command of yours is running in this session, so nothing was sent. \
                     `!send` reaches the operator's own `!` line — the one you typed — and \
                     only while it is running."
                        .to_string(),
                );
            };
            match req {
                Some(id) if run.req.as_deref() != Some(id) => {
                    return Err(format!(
                        "nothing was waiting on `{id}` — the command had ended, or another \
                         head answered first. Nothing was sent."
                    ));
                }
                _ => {}
            }
            (run.stdin.clone(), run.req.clone())
        };
        stdin.send_line(line)?;
        // The card comes down, if it is still the one this answered. Re-locked rather than held:
        // see above.
        {
            let mut g = self.lock();
            if let Some(run) = g.as_mut()
                && run.req == settled
            {
                run.req = None;
            }
        }
        Ok(settled)
    }

    /// The run in flight, for the stop that is about to end it. The host's ender names the jobs it
    /// ends; this is the operator's own command, which the same stop kills and which no other
    /// table knows is the person's.
    fn in_flight(&self) -> Option<(String, String)> {
        self.lock()
            .as_ref()
            .map(|run| (run.job.clone(), run.command.clone()))
    }

    /// See [`Prompts::interrupt`]. The sentence names what was done, for the daemon's log.
    fn interrupt(&self, job: &str) -> Result<String, String> {
        let job = if job.is_empty() {
            self.in_flight().map(|(job, _)| job).unwrap_or_default()
        } else {
            job.to_string()
        };
        let command = self.in_flight().map(|(_, c)| c).unwrap_or_default();
        self.interrupt(&job).map(|how| match how {
            Interrupted::Terminal => format!(
                "`{command}` (`{job}`) is being stopped: the interrupt character went down its \
                 terminal; its wait loop sends SIGINT, then SIGKILL after the grace"
            ),
            Interrupted::SignalledByTheLoop => format!(
                "`{command}` (`{job}`) is being stopped: it has no terminal, so its wait loop's \
                 SIGINT is the interrupt, then SIGKILL after the grace"
            ),
            Interrupted::InputGone => format!(
                "`{command}` (`{job}`) is being stopped; its input was already closed, so the \
                 wait loop's SIGINT and grace are all there is"
            ),
            Interrupted::Already => {
                format!("`{command}` (`{job}`) is already being stopped; nothing was sent twice")
            }
        })
    }
}

impl std::fmt::Debug for Prompts {
    /// By what it is holding, and never the line or the command: a driver that printed its state
    /// would be a second place a person's answer could reach.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.lock();
        f.debug_struct("Prompts")
            .field("session", &self.session)
            .field(
                "run",
                &g.as_ref().map(|r| (r.job.clone(), r.stdin.is_open())),
            )
            .field(
                "card_open",
                &g.as_ref().and_then(|r| r.req.is_some().then_some(())),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::SessionEvent;

    /// A hub with one session, for the events a card raises.
    fn a_hub() -> Arc<Hub> {
        Hub::new("p-1")
    }

    fn events(hub: &Arc<Hub>) -> Vec<SessionEvent> {
        hub.retained().into_iter().map(|e| e.event).collect()
    }

    /// A card is raised once per run, and it names the operator's own command. The second
    /// `asking` for the same run is refused here as well as in the tool
    #[test]
    fn a_card_is_raised_once_for_a_run_and_names_the_operators_command() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        // No run yet: a question about something this daemon never saw start has nowhere to
        // send its answer, so nothing is raised.
        p.asking("j1", Some("Continue? [Y/n]"));
        assert!(events(&hub).is_empty(), "no run, no card");

        p.opened("j1", "sudo apt install mc", Stdin::none());
        p.asking("j1", Some("Continue? [Y/n]"));
        p.asking("j1", Some("Continue? [Y/n]"));
        let raised: Vec<String> = events(&hub)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::PromptRequested {
                    command, question, ..
                } => {
                    assert_eq!(question.as_deref(), Some("Continue? [Y/n]"));
                    Some(command)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            raised,
            vec!["sudo apt install mc".to_string()],
            "one card, naming the command the operator typed"
        );
    }

    /// A run this daemon cannot look at is said out loud, once - and says which fact it is. `!
    /// sudo apt install mc`, the password given, and then nothing
    #[test]
    fn a_run_this_daemon_cannot_look_at_is_said_once_and_names_the_way_in() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        // Nothing running: a report about a run this daemon never saw start has nobody to tell
        // and no command to name.
        p.unreadable("j1", true);
        assert!(
            !events(&hub)
                .into_iter()
                .any(|e| matches!(e, SessionEvent::Warning { .. })),
            "a report about no run says nothing"
        );

        p.opened("j1", "sudo apt install mc", Stdin::none());
        p.unreadable("j1", true);
        p.unreadable("j1", true);
        p.unreadable("j1", true);
        // And no card: the run being in flight is not a reading of the process, and a card here
        // owned the head's keyboard for as long as the run lasted.
        assert!(
            !events(&hub)
                .into_iter()
                .any(|e| matches!(e, SessionEvent::PromptRequested { .. })),
            "an unreadable run raises no card - a card is a reading, and this is a failure to read"
        );
        let said: Vec<String> = events(&hub)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::Warning { code, detail, .. } => Some(format!("{code}: {detail}")),
                _ => None,
            })
            .collect();
        assert_eq!(said.len(), 1, "one sentence for one run: {said:?}");
        assert!(
            said[0].starts_with("operator_run_unreadable:"),
            "the code is the register's, so the head paints it as the caveat it is: {said:?}"
        );
        assert!(
            said[0].contains("sudo apt install mc"),
            "it names the command the person typed: {said:?}"
        );
        assert!(
            said[0].contains("has been quiet for a beat"),
            "a quiet run is told so — it may well be the one that is waiting: {said:?}"
        );
        assert!(
            said[0].contains("!send"),
            "and the way in, which needs no card: {said:?}"
        );
        // A report about a job that is not this run's is about something else, and a new run
        // starts its own once.
        p.unreadable("j2", true);
        assert_eq!(
            events(&hub)
                .into_iter()
                .filter(|e| matches!(e, SessionEvent::Warning { .. }))
                .count(),
            1
        );
        p.opened("j2", "sudo apt install mc", Stdin::none());
        // The other fact, in the other sentence: the run is still writing, so the sentence may
        // not claim the beat it never earned - and it has to say the one thing the person cannot
        // get from their own screen, because a `!` line's output does not land until the run ends.
        p.unreadable("j2", false);
        let all: Vec<String> = events(&hub)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::Warning { detail, .. } => Some(detail),
                _ => None,
            })
            .collect();
        assert_eq!(all.len(), 2, "a second run gets its own sentence: {all:?}");
        assert!(
            all[1].contains("is still writing output"),
            "a run that is writing is told THAT, not told it was quiet: {all:?}"
        );
        assert!(
            !all[1].contains("has been quiet for a beat"),
            "the sentence claims a beat the run did not have: {all:?}"
        );
        assert!(
            all[1].contains("!send"),
            "and the way in is named on this path too: {all:?}"
        );
    }

    /// An unreadable run raises no card, only the sentence. The card that used to sit beside it
    /// was raised on *a run of the operator's own is in flight* - not a reading - and it owned the
    /// head's keyboard for as long as the run lasted: `! sudo` for two minutes took no key.
    #[test]
    fn an_unreadable_run_raises_no_card_and_the_sentence_stays() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        p.opened("j1", "sudo apt install mc", Stdin::none());
        p.unreadable("j1", true);
        assert!(
            !events(&hub)
                .into_iter()
                .any(|e| matches!(e, SessionEvent::PromptRequested { .. })),
            "no card for a run nobody could read: a card is a reading of the process"
        );
        assert!(
            events(&hub).into_iter().any(|e| matches!(
                e,
                SessionEvent::Warning { code, .. } if code == "operator_run_unreadable"
            )),
            "and the sentence stays: `!send` is the way in"
        );
    }

    /// A `!send` into an unreadable run raises nothing and settles nothing, since no card is up.
    /// A reading-backed card's answer settles that one card and brings none back: the next question
    /// is the tool's to report, once its reading has stood still again.
    #[test]
    fn a_cards_answer_settles_that_card_and_a_send_into_an_unreadable_run_settles_none() {
        use std::process::{Command, Stdio};
        let mut cat = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("a cat to write to");
        let pipe = cat.stdin.take().expect("the pipe");
        let stdin = Stdin::pipe(pipe);
        let cards = |hub: &Arc<Hub>| {
            events(hub)
                .into_iter()
                .filter_map(|e| match e {
                    SessionEvent::PromptRequested { req_id, .. } => Some(req_id),
                    _ => None,
                })
                .collect::<Vec<String>>()
        };

        // Run one: unreadable. `!send` is the whole way in, and nothing is raised or settled.
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        p.opened("j1", "sudo apt install mc", stdin.clone());
        p.unreadable("j1", true);
        assert!(
            p.send("p-1", None, "n")
                .expect("the line went into the pipe")
                .is_none(),
            "no card was up, so no card was answered"
        );
        assert!(
            cards(&hub).is_empty(),
            "a `!send` must not be answered with a card"
        );
        p.ended("j1");

        // Run two: a reading-backed card. Its answer settles it and does not bring it back.
        p.opened("j2", "apt install mc", stdin);
        p.asking("j2", Some("Continue? [Y/n]"));
        let card = cards(&hub).last().cloned().expect("the card was raised");
        let settled = p
            .send("p-1", Some(&card), "y")
            .expect("the answer went into the pipe");
        assert_eq!(settled.as_deref(), Some(card.as_str()));
        let raised = cards(&hub);
        assert_eq!(raised.len(), 1, "one card for one question: {raised:?}");
        // And the answered card can no longer answer anything.
        let refused = p
            .send("p-1", Some(&card), "y")
            .expect_err("the answered card is spent");
        assert!(refused.contains("nothing was waiting"), "{refused}");
        let _ = cat.kill();
        let _ = cat.wait();
    }

    /// The run's start is the one word a head gets that its `!` line is a command in flight: the
    /// job a promote moves, and the command as typed. Once per run, and never for a run this
    /// driver was not told of.
    #[test]
    fn a_run_starting_is_announced_with_its_job_and_its_command() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        p.asking("j1", None);
        p.ended("j1");
        assert!(
            !events(&hub)
                .into_iter()
                .any(|e| matches!(e, SessionEvent::OperatorShellStarted { .. })),
            "nothing started, so nothing is announced"
        );
        p.opened("j1", "sudo ~/bench/ramtest.sh", Stdin::none());
        let started: Vec<(String, String)> = events(&hub)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::OperatorShellStarted { job, command } => Some((job, command)),
                _ => None,
            })
            .collect();
        assert_eq!(
            started,
            vec![("j1".to_string(), "sudo ~/bench/ramtest.sh".to_string())],
            "the start is announced once, with the handle and the command as typed"
        );
    }

    /// A run that ends takes its card down, and the settlement says nobody answered it - without
    /// which a person would type an answer into a program that had already exited.
    #[test]
    fn the_run_ending_takes_the_card_down() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        p.opened("j1", "apt install mc", Stdin::none());
        p.asking("j1", Some("Continue? [Y/n]"));
        let req = events(&hub)
            .into_iter()
            .find_map(|e| match e {
                SessionEvent::PromptRequested { req_id, .. } => Some(req_id),
                _ => None,
            })
            .expect("a card was raised");
        p.ended("j1");
        let settled = events(&hub)
            .into_iter()
            .find_map(|e| match e {
                SessionEvent::PromptSettled { req_id, sent, by } => Some((req_id, sent, by)),
                _ => None,
            })
            .expect("the card was settled");
        assert_eq!(settled.0, req);
        assert!(!settled.1, "nothing was sent — the command ended");
        assert!(
            settled.2.contains("ended"),
            "the settlement says why: {}",
            settled.2
        );
        // And a second `ended` for the same job is a no-op rather than a second settlement.
        p.ended("j1");
        let settlements = events(&hub)
            .into_iter()
            .filter(|e| matches!(e, SessionEvent::PromptSettled { .. }))
            .count();
        assert_eq!(settlements, 1);
    }

    /// A stale card cannot answer a later command, and it is refused in a sentence rather than
    /// silently. The whole of why the card carries a `req_id`
    #[test]
    fn a_card_for_a_run_that_is_gone_cannot_answer_the_next_one() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        p.opened("j1", "apt install mc", Stdin::none());
        p.asking("j1", Some("Continue? [Y/n]"));
        let old = events(&hub)
            .into_iter()
            .find_map(|e| match e {
                SessionEvent::PromptRequested { req_id, .. } => Some(req_id),
                _ => None,
            })
            .expect("a card was raised");
        p.ended("j1");
        p.opened("j2", "sleep 300", Stdin::none());

        let refused = p
            .send("p-1", Some(&old), "Y")
            .expect_err("the old card must not answer the new run");
        assert!(refused.contains(&old), "{refused}");
        assert!(
            refused.contains("nothing was waiting"),
            "the refusal says what happened: {refused}"
        );
        // And with nothing running at all, the manual form is refused with its own sentence.
        p.ended("j2");
        let nothing = p.send("p-1", None, "Y").expect_err("nothing is running");
        assert!(nothing.contains("no command of yours"), "{nothing}");
        // The driver is for one session, and it says so rather than writing somewhere else.
        let wrong = p
            .send("p-2", None, "Y")
            .expect_err("another session's send must not reach this run");
        assert!(wrong.contains("p-2"), "{wrong}");
    }

    /// `opened` replaces a run, and settles the card the old one left up. A session runs one
    /// operator command at a time, so reaching `opened` with a run already held means the
    /// previous one's `Ended` never arrived.
    #[test]
    fn a_second_run_settles_the_first_ones_card() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        p.opened("j1", "apt install mc", Stdin::none());
        p.asking("j1", Some("Continue? [Y/n]"));
        p.opened("j2", "sleep 300", Stdin::none());
        let settled = events(&hub)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::PromptSettled { sent, by, .. } => Some((sent, by)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(settled.len(), 1);
        assert!(!settled[0].0);
        assert!(
            settled[0].1.contains("a new command started"),
            "{settled:?}"
        );
        // And the new run can raise its own card.
        p.asking("j2", None);
        assert!(
            events(&hub)
                .into_iter()
                .any(|e| matches!(e, SessionEvent::PromptRequested { .. })),
            "the new run's card is raised"
        );
    }

    /// Esc on a run: the request is on the hub's channel - before anything is written, so the
    /// run's wait loop finds it whenever it wakes - and the interrupt character went down the
    /// run's own terminal. A run with no terminal (a pipe) is still recorded, and the loop's
    /// SIGINT is the interrupt; a run whose input is closed is recorded too.
    #[test]
    fn esc_on_a_run_records_the_request_and_writes_the_character_down_its_terminal() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        // Nothing running: refused in a sentence, and nothing recorded for a later run to take.
        let refused = p.interrupt("").expect_err("nothing is running");
        assert!(refused.contains("no command of yours"), "{refused}");
        assert_eq!(
            hub.run_interrupt_channel().lock().unwrap().take(),
            None,
            "a refused Esc leaves nothing on the channel"
        );

        // A real pty: the character is the line discipline's business, so the master is real.
        let pty = letibot_tools::exec::pty::Pty::open().expect("a pty on this box");
        let slave = pty.slave_path().to_string();
        let master = pty.into_master();
        p.opened("j1", "sudo apt install mc", Stdin::terminal(master, slave));
        // An Esc aimed at a run that has ended cannot stop this one.
        let stale = p.interrupt("j0").expect_err("not the run in flight");
        assert!(
            stale.contains("`j0` is not the command in flight"),
            "{stale}"
        );
        assert_eq!(
            hub.run_interrupt_channel().lock().unwrap().take(),
            None,
            "an Esc aimed at another run records nothing"
        );

        assert_eq!(
            p.interrupt("j1").expect("the run is stopped"),
            Interrupted::Terminal,
            "the character went down the terminal"
        );
        assert_eq!(
            hub.run_interrupt_channel().lock().unwrap().take(),
            Some("j1".into()),
            "and the loop's request names the job"
        );
        // A second Esc while that one is pending sends nothing twice.
        assert_eq!(p.interrupt("j1").expect("answered"), Interrupted::Already);
        assert_eq!(
            hub.run_interrupt_channel().lock().unwrap().take(),
            None,
            "nothing was recorded a second time"
        );

        // A run on a pipe: the character cannot go, and the request is the loop's alone.
        let mut cat = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("a cat");
        let pipe = cat.stdin.take().expect("the pipe");
        p.opened("j2", "sleep 300", Stdin::pipe(pipe));
        assert_eq!(
            p.interrupt("").expect("the run is stopped"),
            Interrupted::SignalledByTheLoop
        );
        assert_eq!(
            hub.run_interrupt_channel().lock().unwrap().take(),
            Some("j2".into())
        );
        let _ = cat.kill();
        let _ = cat.wait();

        // The driver's door: an empty job is whatever is in flight, and the sentence names it.
        p.opened("j3", "top", Stdin::none());
        let said = PromptDriver::interrupt(p.as_ref(), "").expect("the run is stopped");
        assert!(said.contains("`top` (`j3`) is being stopped"), "{said}");
        assert_eq!(
            hub.run_interrupt_channel().lock().unwrap().take(),
            Some("j3".into())
        );
    }

    /// A password card the run raised comes down when the run is stopped: its asker is about to die
    /// with it, and a card left up would take a password for a program that is gone. The settlement
    /// says why, and is not a refusal by the person.
    #[test]
    fn stopping_a_run_settles_the_password_card_it_raised() {
        let hub = a_hub();
        let p = Prompts::new("p-1", hub.clone());
        let (card, _wait) = hub.request_secret(
            &letibot_sessionlog::vault::SecretWant {
                command: "sudo apt install mc".into(),
                ..Default::default()
            },
            u64::MAX,
        );
        p.opened("j1", "sudo apt install mc", Stdin::none());
        assert_eq!(p.interrupt("j1").expect("stopped"), Interrupted::InputGone);
        let settled = events(&hub)
            .into_iter()
            .find_map(|e| match e {
                SessionEvent::SecretSettled { req_id, given, by } => Some((req_id, given, by)),
                _ => None,
            })
            .expect("the card was settled");
        assert_eq!(settled.0, card);
        assert!(!settled.1, "nothing was given");
        assert!(
            settled.2.contains("stopped"),
            "the settlement names the stop, not a refusal: {}",
            settled.2
        );
        // And a card raised for another command is left alone.
        let (other, _wait) = hub.request_secret(
            &letibot_sessionlog::vault::SecretWant {
                command: "ssh prod".into(),
                ..Default::default()
            },
            u64::MAX,
        );
        p.opened("j2", "sleep 300", Stdin::none());
        p.interrupt("j2").expect("stopped");
        assert!(
            !events(&hub).into_iter().any(
                |e| matches!(&e, SessionEvent::SecretSettled { req_id, .. } if *req_id == other)
            ),
            "another command's card was settled"
        );
    }
}
