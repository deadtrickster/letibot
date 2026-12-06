//! The authorisation trail, a mirror of what was said rather than a walk over the transcript: every `User` row looks alike, so the speaker is recorded where known.
//! Also the two rows a question and its answer become, the same provenance question for the head's own door.

use super::*;

struct Said {
    speaker: Speaker,
    /// At most [`UTTERANCE_CHARS`] characters - see [`TrailMirror::say`]. The brief slot is the one
    /// `Said` that holds the whole text, and [`TrailMirror::trail`] clips it on the way out.
    text: String,
    /// It was longer than that when it was said, and says so - the flag is what
    /// `Utterance::clipped` reports, and it is recorded here rather than recomputed
    /// because the text this struct holds is already the clipped one.
    clipped: bool,
    /// Which turn of this session it belongs to.
    turn: u32,
    /// When it was said. `None` for a row rebuilt from the store - see
    /// [`TrailMirror`].
    at: Option<Instant>,
}

/// The authorisation trail's source, and why it is a mirror rather than a walk over `session.items`:
/// every `User` row looks identical in the transcript, so calling them all the operator's would let
/// the harness authorise itself. The provenance is known only at the append, so it is recorded there.
#[derive(Default)]
pub struct TrailMirror {
    inner: Mutex<TrailInner>,
}

#[derive(Default)]
struct TrailInner {
    said: Vec<Said>,
    /// The sentence this session opened with, held outside the window. R430: `said` keeps the last
    /// [`TRAIL_SCAN`] utterances and shows [`TRAIL_UTTERANCES`], so the brief is gone from what an
    /// adjudicator is shown long before the delete it asked for. Set once, by the door that spoke
    /// first - see [`TrailMirror::set_brief`] - and read two ways: [`TrailMirror::trail`] puts it
    /// back in the list, [`TrailMirror::brief`] hands the whole text to the gate.
    brief: Option<Said>,
    /// Every transcript item this session has, of any kind. The denominator.
    items: usize,
    /// The turn currently being served. 0 before the first one.
    turn: u32,
    /// The agent's most recent statement of what it is doing, for the guard to connect the operator's
    /// words to a call with. Never an authorisation and never citable. One line, replaced rather than
    /// accumulated, because the question is what it is doing NOW.
    claim: Option<String>,
}

impl TrailMirror {
    fn lock(&self) -> std::sync::MutexGuard<'_, TrailInner> {
        // Session state, not a safety boundary: recovering a poisoned guard is
        // right, because losing the trail would turn a panic somewhere else into a
        // gate that suddenly cannot see what authorised anything.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A turn is starting. `turns_ago` is measured from here.
    pub(crate) fn begin_turn(&self) {
        self.lock().turn += 1;
    }

    /// The denominator: every item this session appended, of any kind. Kept apart from
    /// [`TrailMirror::say`] because collapsing the two is the defect `TrailProvenance` exists to stop:
    /// `0 of 41 messages` is a measurement and `0` is not.
    pub(crate) fn note_items(&self, n: usize) {
        self.lock().items += n;
    }

    /// Record one thing that was said, with the provenance only the caller knows. Two caps, and both
    /// were already the only values anything read (`trail()` takes the last sixty and clips each to six
    /// hundred), so this is a memory bound and not a behaviour change.
    pub(crate) fn say(&self, speaker: Speaker, text: &str, at: Option<Instant>) {
        if text.trim().is_empty() {
            return;
        }
        let clipped = text.chars().count() > UTTERANCE_CHARS;
        let stored: String = if clipped {
            text.chars().take(UTTERANCE_CHARS).collect()
        } else {
            text.to_string()
        };
        let mut g = self.lock();
        let turn = g.turn;
        g.said.push(Said {
            speaker,
            text: stored,
            clipped,
            turn,
            at,
        });
        Self::keep_the_last_scan(&mut g.said);
    }

    /// Drop everything past the [`TRAIL_SCAN`] the walk can reach: one statement in one place, because
    /// `say` and `seed` must not disagree about how long the trail is.
    fn keep_the_last_scan(said: &mut Vec<Said>) {
        if said.len() > TRAIL_SCAN {
            let drop = said.len() - TRAIL_SCAN;
            said.drain(..drop);
        }
    }

    /// Record the session's opening sentence, once. Called by the door whose words are a person's
    /// or a peer's - never by the harness's own rows, since a composed notice that happens to name
    /// a path must not become authority for deleting it.
    ///
    /// This is R399's other half, and the one nothing else could fix: the window is
    /// [`TRAIL_UTTERANCES`] of [`TRAIL_SCAN`], so by the time a session reaches the call the brief
    /// asked for, the brief is not in what the adjudicator reads. The slot is not a promotion
    /// either: the speaker recorded is the one the words arrived with, so a peer's brief is shown
    /// as context and still cannot be cited as an operator's word.
    pub(crate) fn set_brief(&self, speaker: Speaker, text: &str, at: Option<Instant>) {
        if text.trim().is_empty() {
            return;
        }
        let mut g = self.lock();
        if g.brief.is_some() {
            return;
        }
        g.brief = Some(Said {
            speaker,
            // The whole text, not the [`UTTERANCE_CHARS`] clip: this slot is read for a PATH, and a
            // path past the six-hundredth character is still a path the brief named. What the model
            // is shown is clipped in `trail()`, so that bound does not move.
            text: text.to_string(),
            clipped: text.chars().count() > UTTERANCE_CHARS,
            turn: g.turn,
            at,
        });
    }

    /// The session's opening sentence, unclipped - what
    /// [`letibot_tools::briefed`] matches a delete against, through
    /// [`AdjudicatedGate::with_brief_source`](letibot_tools::adjudicate::AdjudicatedGate::with_brief_source).
    /// `None` until a door has spoken: a session that has said nothing has no brief.
    pub fn brief(&self) -> Option<String> {
        self.lock().brief.as_ref().map(|b| b.text.clone())
    }

    /// What the trail holds, in bytes of text and in utterances - the third term of a
    /// hub's [`Footprint`](letibot_sessionlog::hub::Footprint), read live because this is
    /// already shared behind its own lock.
    pub(crate) fn held(&self) -> (usize, usize) {
        let g = self.lock();
        // The brief slot is held as long as the session lives and is not in `said` once the window
        // has moved past it, so it is counted here rather than left out of the footprint.
        let brief = g.brief.as_ref().map(|b| b.text.len()).unwrap_or(0);
        (
            g.said.iter().map(|s| s.text.len()).sum::<usize>() + brief,
            g.said.len(),
        )
    }

    /// Seed from a transcript rebuilt out of the store. The speaker comes off the row, so the
    /// session's own notices are not citable as the operator's. A row without the field reads as
    /// `Operator`, except a child's first row, which is its parent's brief.
    pub(crate) fn seed(&self, items: &[TranscriptItem], child: bool) {
        let mut g = self.lock();
        g.items = items.len();
        g.said.clear();
        let mut brief = child;
        for (i, item) in items.iter().enumerate() {
            if let TranscriptItem::User { parts, speaker } = item {
                let the_brief = std::mem::take(&mut brief);
                let text: String = parts
                    .iter()
                    .filter_map(|p| match p {
                        UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.trim().is_empty() {
                    continue;
                }
                // The same two caps a live utterance gets - see `say`. A resumed session's
                // rows are the same text by the same rule, so a seeded trail and a live one
                // are one bound.
                let clipped = text.chars().count() > UTTERANCE_CHARS;
                // The two `Speaker` enums meet here and nowhere else, matched inline rather than
                // behind a `From`, so the one place they touch is the one place a reader looks for
                // the mapping.
                let row_speaker = match speaker {
                    letibot_transcript::Speaker::Operator if the_brief => Speaker::Agent,
                    letibot_transcript::Speaker::Operator => Speaker::Operator,
                    // A peer's line is context, never an authorisation.
                    letibot_transcript::Speaker::Agent
                    | letibot_transcript::Speaker::Peer { .. } => Speaker::Agent,
                };
                if g.brief.is_none()
                    // Words spoken TO the session, and not one of its own rows: a session's first
                    // `User` row is just as likely to be a turn-start notice the harness composed,
                    // and a composed line that happens to name a path must not become authority
                    // for deleting it. The same test the live door applies - see
                    // [`TrailMirror::set_brief`].
                    && matches!(
                        speaker,
                        letibot_transcript::Speaker::Operator
                            | letibot_transcript::Speaker::Peer { .. }
                    )
                {
                    // A resumed session, or a child opened before this code existed, has no slot:
                    // its first such row IS its brief, and the window will drop it like any other.
                    // The speaker is the row's, so a parent's brief is still not this session's
                    // operator's word - the same mapping the row gets, and the reason
                    // [`letibot_tools::briefed`] matches on the path instead of citing it.
                    g.brief = Some(Said {
                        speaker: row_speaker,
                        text: text.clone(),
                        clipped,
                        turn: i as u32,
                        at: None,
                    });
                }
                let text: String = if clipped {
                    text.chars().take(UTTERANCE_CHARS).collect()
                } else {
                    text
                };
                g.said.push(Said {
                    speaker: row_speaker,
                    text,
                    clipped,
                    // Item index as a stand-in turn: the ordering is right and the
                    // distances are monotone, which is what `turns_ago` is read for.
                    turn: i as u32,
                    at: None,
                });
                Self::keep_the_last_scan(&mut g.said);
            }
        }
        g.turn = items.len() as u32;
    }

    /// What the agent last said it was doing, bounded the way an utterance is.
    pub(crate) fn claim(&self) -> Option<String> {
        self.lock().claim.clone()
    }

    /// Record it. Called with the assistant's own prose for a turn - the sentence
    /// before the tool calls, which is where a model says what it is about to do.
    pub(crate) fn claims(&self, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        let mut g = self.lock();
        g.claim = Some(t.chars().take(UTTERANCE_CHARS).collect());
    }

    /// The trail, walked backwards. What
    /// [`AdjudicatedGate::with_trail_source`] installs.
    pub fn trail(&self) -> AuthorisationTrail {
        let g = self.lock();
        let now = Instant::now();
        let mut scanned = g.said.len().min(TRAIL_SCAN);
        // The brief goes back into the list (R399: the sentence that opened the session is the one
        // the work was asked for by, and the window drops it long before the call it authorised).
        // Shown, not promoted: the speaker is the one the words arrived with, so a peer's brief is
        // context here and cannot be cited as an operator's word — the authority a brief carries
        // for a delete is matched on the PATH at the gate's 4c, by
        // [`letibot_tools::briefed`], and never read out of this list.
        let brief = g.brief.as_ref().and_then(|b| {
            let text: String = b.text.chars().take(UTTERANCE_CHARS).collect();
            // Still inside the window means it is already in the list below: a row shown twice is
            // the same citation counted twice. Compared on the rendered text, because the slot
            // holds the whole brief and the window holds the clip.
            if g.said.iter().any(|s| s.text == text) {
                None
            } else {
                scanned += 1;
                Some((b, text))
            }
        });
        // One of the shown utterances is the brief, so the window gives up one of its own: the cap
        // on what a model is shown does not move because this row came back.
        let budget = if brief.is_some() {
            TRAIL_UTTERANCES.saturating_sub(1)
        } else {
            TRAIL_UTTERANCES
        };
        let mut utterances: Vec<Utterance> = Vec::new();
        for said in g.said.iter().rev().take(TRAIL_SCAN) {
            if utterances.len() >= budget {
                break;
            }
            // The text is stored already clipped, so `clipped` comes off the record and the
            // comparison is kept as the belt to that pair of braces: a row this struct did not
            // write (there is none today) would still read correctly.
            let clipped = said.clipped || said.text.chars().count() > UTTERANCE_CHARS;
            utterances.push(Utterance {
                speaker: said.speaker,
                text: if clipped {
                    said.text.chars().take(UTTERANCE_CHARS).collect()
                } else {
                    said.text.clone()
                },
                clipped,
                turns_ago: g.turn.saturating_sub(said.turn),
                seconds_ago: said.at.map(|t| now.duration_since(t).as_secs()),
            });
        }
        if let Some((b, text)) = brief {
            // Last in a newest-first list, which is where the oldest row belongs: this was said
            // before everything the window still holds, and `turns_ago` says how far before.
            utterances.push(Utterance {
                speaker: b.speaker,
                text,
                clipped: b.clipped || b.text.chars().count() > UTTERANCE_CHARS,
                turns_ago: g.turn.saturating_sub(b.turn),
                seconds_ago: b.at.map(|t| now.duration_since(t).as_secs()),
            });
        }
        // The denominator is what was LOOKED AT, not what came back: deriving it from the result
        // collapses "I looked at 41 messages and 0 were the operator's" into "I looked at 0".
        AuthorisationTrail::from_messages(utterances, scanned.max(g.items.min(TRAIL_SCAN)))
    }
}

// ---------------------------------------------------------------------------
// A question the model asked, and the answer a person gave it
// ---------------------------------------------------------------------------

/// The tool whose call is an exchange with a person rather than a piece of work. Spelled here and
/// not imported, because at this layer the name means *the one call whose result carries a person's
/// own utterance*, a fact about the transcript and not about the schema.
pub(crate) const ASK_USER_QUESTION: &str = "ask_user_question";

/// The person's own words, exactly: what their row carries, or `None` when there is no honest way to
/// state them. The parts are read off the ANSWER and nothing of ours is prepended, because a citable
/// utterance with a harness sentence glued to it is a citable utterance of the wrong thing.
pub(crate) fn operator_answer_text(asked: &crate::answers::Asked) -> Option<String> {
    let a = &asked.answer;
    if a.abstain {
        return Some("abstain".to_string());
    }
    let mut said: Vec<String> = Vec::new();
    if let Some(i) = a.option {
        said.push(asked.question.options.get(i)?.clone());
    }
    if let Some(n) = a.note.as_deref().filter(|n| !n.trim().is_empty()) {
        said.push(n.trim().to_string());
    }
    if let Some(f) = a.free.as_deref().filter(|f| !f.trim().is_empty()) {
        said.push(f.trim().to_string());
    }
    if said.is_empty() {
        return None;
    }
    Some(said.join("\n"))
}

/// The question, as the SESSION's own row and never the operator's: the trail would otherwise quote
/// it back as authorisation for the answer to it. The options are a list, one per line, so an option
/// holding ` | ` is not read as two.
pub(crate) fn question_row_text(asked: &crate::answers::Asked) -> String {
    let q = &asked.question;
    let mut said = format!("asked: {}", q.text.trim());
    if !q.options.is_empty() {
        said.push_str("\noptions offered:");
        for o in &q.options {
            said.push_str("\n- ");
            said.push_str(&o.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    said
}

/// The two rows the person's half of a question makes, as a free function so the shape is testable
/// without a daemon, a model or a socket. The order is the question and then the answer; where they
/// land beside the call's own result is `Harness::settle_asked`'s business.
pub(crate) fn asked_rows(asked: &crate::answers::Asked, said: &str) -> [TranscriptItem; 2] {
    [
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text {
                text: question_row_text(asked),
            }],
        },
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![UserPart::Text {
                text: said.to_string(),
            }],
        },
    ]
}
