//! `ask_user_question` - the only tool whose result is a claim about what a person said. If nobody
//! answered, the outcome is [`ToolOutcome::NotRun`], never a default or a guess.
//! ```text
//!   QuestionAnswer { option: Option<usize>, note: Option<String>, free: Option<String>,
//!                    abstain: bool }
//! ```
//! Separate fields keep a note with the option it qualifies; [`QuestionAnswer::validate`] is the only
//! door into an `Ok`. An abstention has its own class, `Abstained`, not `not_run`.

use letibot_transcript::ToolOutcome;
use serde_json::Value;

use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// What is being asked.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Question {
    pub text: String,
    /// The answers offered, if any. An empty list is an open question.
    pub options: Vec<String>,
    /// The operator's own verb an option runs when it is chosen, parallel to `options` and
    /// empty where no option carries one. The model OFFERS it; running it is the harness's act,
    /// under the identity of the person who chose it - see [`Questioner::take_verb_run`].
    pub verbs: Vec<Option<String>>,
    /// Why the model is stuck, in one line. Shown to the person; never used to
    /// derive an answer.
    pub because: String,
    /// The option the model would take if nobody answers in time, as an index into
    /// `options`: the model's choice and never the person's, said to be one and logged
    /// ([`Questioner::defaulted`]) - with nowhere to log it, it is not taken.
    pub default: Option<usize>,
    /// How long to wait before the default is taken. Only with a `default`.
    pub timeout: Option<std::time::Duration>,
}

impl Question {
    /// The verb option `i` carries. Kept behind one door so a `verbs` list shorter than
    /// `options` - the ordinary case - is not a bounds check every caller writes.
    pub fn verb(&self, i: usize) -> Option<&str> {
        self.verbs.get(i).and_then(|v| v.as_deref())
    }
}

/// What a person said, and the type that goes on the wire: four independent fields - a
/// choice, a qualification on that choice, a sentence typed instead of choosing, and a
/// deliberate no-answer - none of which folds into another.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuestionAnswer {
    /// Index into the question's `options`. One keystroke, which is the point of
    /// offering options at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<usize>,
    /// A qualification on the chosen option. Requires `option`: a note qualifying
    /// nothing is not a note, and silently promoting it to free text would be the
    /// harness deciding what a person meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A typed answer, and a first-class one. Named explicitly against Claude
    /// Code's *"chat later"*, which turns a question into a suspended turn rather
    /// than an answered one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free: Option<String>,
    /// A deliberate no-answer, which is an answer: it stands alone ([`Self::validate`]),
    /// and a model that receives it must state the assumption it would otherwise make.
    /// Not an empty `free`, because silence, an empty answer and this are three facts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub abstain: bool,
}

/// `skip_serializing_if` for [`QuestionAnswer::abstain`].
fn is_false(b: &bool) -> bool {
    !*b
}

impl QuestionAnswer {
    pub fn choosing(option: usize) -> Self {
        QuestionAnswer {
            option: Some(option),
            ..Default::default()
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn free(text: impl Into<String>) -> Self {
        QuestionAnswer {
            free: Some(text.into()),
            ..Default::default()
        }
    }

    /// A deliberate no-answer. The only way to spell one, and it stands alone.
    pub fn abstaining() -> Self {
        QuestionAnswer {
            abstain: true,
            ..Default::default()
        }
    }

    /// The only door into an `Ok`. Every rule of the ask is here, and each
    /// failure is a `not_run` rather than a repair.
    pub fn validate(&self, offered: usize) -> Result<(), AskError> {
        let has_free = self.free.as_deref().is_some_and(|f| !f.trim().is_empty());
        let has_note = self.note.as_deref().is_some_and(|n| !n.trim().is_empty());
        // First, and alone. An abstention is a whole answer; one that also
        // carries a choice is two claims in one frame, and choosing between them
        // would be the harness deciding what a person meant.
        if self.abstain {
            return if self.option.is_some() || has_free || has_note {
                Err(AskError::AbstainedAndAnswered)
            } else {
                Ok(())
            };
        }
        if self.option.is_none() && !has_free {
            if has_note {
                return Err(AskError::NoteQualifiesNothing);
            }
            return Err(AskError::Empty);
        }
        if has_note && self.option.is_none() {
            return Err(AskError::NoteQualifiesNothing);
        }
        if let Some(i) = self.option
            && i >= offered
        {
            return Err(AskError::Nonconforming { chose: i, offered });
        }
        Ok(())
    }

    /// How it reads back to the model, given the question it answers.
    pub fn render(&self, q: &Question) -> String {
        let mut s = String::new();
        if self.abstain {
            // Said as what they did, not as what they did not: "abstained" is the
            // act, and the parenthesis is the definition a model cannot infer.
            s.push_str(
                "abstained: they deliberately did not answer this one (no choice, no note, \
                 no words)\n",
            );
        }
        if let Some(i) = self.option {
            let label = q.options.get(i).map(|s| s.as_str()).unwrap_or("(unknown)");
            s.push_str(&format!("chose option {i}: {label}\n"));
            if let Some(n) = &self.note {
                // On its own line and labelled, because a note that reads as part
                // of the option label is a note that changes what the option said.
                s.push_str(&format!("with the note: {}\n", n.trim()));
            }
        }
        if let Some(f) = &self.free {
            s.push_str(&format!("and said: {}\n", f.trim()));
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskError {
    /// Nothing is attached that could be asked.
    NoHead(String),
    /// It was posted and nobody answered.
    Unanswered(String),
    /// It was posted and the deadline passed with no answer - the one silence a
    /// question's `default` may be taken on. An interrupt is [`Self::Unanswered`]: the
    /// operator was there.
    Expired(String),
    /// An answer chose an option index the question never offered.
    Nonconforming { chose: usize, offered: usize },
    /// An answer arrived with nothing in it.
    Empty,
    /// A note arrived with no option chosen, so it qualifies nothing.
    NoteQualifiesNothing,
    /// An abstention arrived carrying a choice, a note or words.
    AbstainedAndAnswered,
    /// An answer came back with no answerer.
    Anonymous,
    /// The head was there and the ask itself broke.
    Transport(String),
    /// Not an answer to a question, and not a refusal either: the ask itself was rejected
    /// before it was posted, because an option offered the person a keystroke the operator
    /// could not type. Nothing was asked, so nobody has answered.
    Unaskable(String),
    /// The other vocabulary's reply arrived for this question: not [`Self::Transport`],
    /// because nothing failed to be delivered. `Hub::submit` refuses it at the door, so
    /// this is the belt to that pair of braces and the arm has to say something.
    NotAnAnswer(String),
}

impl AskError {
    /// All of them are `NotRun`: no branch here produces `Ok`, `Abstained` or `Denied`, so
    /// a failed ask never becomes an answer and never becomes a claim about the world.
    pub fn outcome(&self) -> ToolOutcome {
        ToolOutcome::NotRun {
            why: self.to_string(),
        }
    }
}

impl std::fmt::Display for AskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AskError::NoHead(w) => write!(f, "{w}"),
            AskError::Unanswered(w) | AskError::Expired(w) => write!(f, "{w}"),
            AskError::Nonconforming { chose, offered } => write!(
                f,
                "an answer chose option {chose} and only {offered} option(s) were offered, \
                 so it was not accepted and NOBODY has answered this question."
            ),
            AskError::Empty => write!(
                f,
                "an answer arrived with no option chosen, no note and no text, so there is \
                 nothing in it and NOBODY has answered this question. An empty answer is \
                 not a shrug the harness may interpret."
            ),
            AskError::NoteQualifiesNothing => write!(
                f,
                "a note arrived with no option chosen, so it qualifies nothing and was not \
                 accepted; NOBODY has answered this question. A note goes WITH a choice. \
                 Reading it as a free-form answer instead would be the harness deciding \
                 what a person meant, which it does not do."
            ),
            AskError::AbstainedAndAnswered => write!(
                f,
                "an answer said the person was abstaining and also carried a choice, a note \
                 or words, so it was not accepted and NOBODY has answered this question. \
                 Nobody's answer is both, and picking which half they meant is not the \
                 harness's to do."
            ),
            AskError::Anonymous => write!(
                f,
                "an answer came back with no answerer attached, so there is no person to \
                 attribute it to and it was not accepted. NOBODY has answered this \
                 question."
            ),
            AskError::Unaskable(w) => {
                write!(f, "the question was refused before it was asked: {w}")
            }
            AskError::Transport(e) => write!(
                f,
                "the question could not be delivered ({e}), so NOBODY was asked and \
                 nobody answered."
            ),
            AskError::NotAnAnswer(e) => write!(
                f,
                "what came back was not an answer to a question ({e}), so it settles \
                 nothing and NOBODY has answered this question."
            ),
        }
    }
}

/// The seam to whatever can reach a person: a TUI, the flowy connector, an ACP
/// client.
pub trait Questioner: Send + Sync {
    /// Post the question and wait for an answer, or say why there is none. The `String`
    /// is who answered, read from the head and never from the answer itself: an answer
    /// that could name its own answerer could name somebody else.
    fn ask(&self, q: &Question) -> Result<(QuestionAnswer, String), AskError>;

    /// For `EXPLAIN`: who could actually be asked in this session.
    fn describe(&self) -> String;

    /// The model's default was taken because nobody answered `q` in time: write it down
    /// where the operator will find it. `None` is a questioner with nowhere to write, and
    /// then the default is not taken - an unlogged auto-decision cannot be reviewed.
    fn defaulted(&self, _q: &Question, _waited: std::time::Duration) -> Option<String> {
        None
    }

    /// The operator's verb the last answer ran, taken so it cannot be read twice, said in
    /// the words the model is given. A questioner with no door to the operator's own verbs
    /// answers `None`, and then nothing ran and the payload says so.
    fn take_verb_run(&self) -> Option<String> {
        None
    }
}

/// How long a `default` waits when the model gives no `timeout_s`, and the bounds a
/// given one is held to.
pub const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
const MIN_TIMEOUT_S: u64 = 30;
const MAX_TIMEOUT_S: u64 = 3600;

/// The default, and it refuses: there is no head, so every call is `NotRun` and the
/// sentence says who was not reached - a model that gets this back knows it is stuck
/// rather than believing it was told to proceed.
#[derive(Debug, Default, Clone, Copy)]
pub struct Headless;

impl Questioner for Headless {
    fn ask(&self, _q: &Question) -> Result<(QuestionAnswer, String), AskError> {
        Err(AskError::NoHead(
            "no head is attached to this session, so NOBODY was asked and nobody \
             answered. This is not a refusal and it is not permission to proceed on an \
             assumption: the question is still open. State the assumption you would have \
             to make, and stop, or take the path that does not need the answer."
                .into(),
        ))
    }

    fn describe(&self) -> String {
        "none attached — every `ask_user_question` call refuses with not_run".into()
    }
}

/// The tool.
pub struct AskUserQuestion {
    pub questioner: std::sync::Arc<dyn Questioner>,
}

impl AskUserQuestion {
    pub fn new(questioner: std::sync::Arc<dyn Questioner>) -> Self {
        AskUserQuestion { questioner }
    }
}

/// The most options one question may offer before the tool trims and says so.
const MAX_OPTIONS: usize = 8;

impl Tool for AskUserQuestion {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "ask_user_question",
            "Ask the person driving this session a question and wait for the answer. \
             Give `question`; optionally `options`, `because`, `default` (one of `options`) \
             and `timeout_s` (30..3600, default 300; needs `default`). They can always reply \
             freely; offer only real options. They answer with a choice, a choice with \
             their note, words of their own, or an abstention — an abstention is an \
             answer: they will not decide, so proceed and state the assumption you proceed \
             on. If nobody is attached or nobody answers in time, it returns no result — \
             never a default you did not give. With `default`, that choice is taken at the \
             deadline, attributed to you and logged for review; use it only for a choice \
             safe without them. An `{label, verb}` option runs that operator `/` line when \
             chosen — their act, not yours.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "The question, answerable without reading the transcript."},
                    "options": {
                        "type": "array",
                        "items": {
                            "anyOf": [
                                {"type": "string"},
                                {
                                    "type": "object",
                                    "properties": {
                                        "label": {"type": "string", "description": "What the person reads and chooses."},
                                        "verb": {"type": "string", "description": "Optional operator `/` line this option runs, e.g. `queue approve ENTRY-ID`; only they can cause it; must name a daemon verb."}
                                    },
                                    "required": ["label"]
                                }
                            ]
                        },
                        "description": "Answers to choose between; omit for open. Strings or `{label, verb}` to run an operator `/` verb. A person may answer in their own words or abstain."
                    },
                    "because": {"type": "string", "description": "One line: what you are stuck on and why the answer changes what you do."},
                    "default": {"type": "string", "description": "One of `options` exactly; taken if nobody answers in time. Omit to wait indefinitely."},
                    "timeout_s": {"type": "integer", "description": "Seconds before `default` is taken (30..3600, default 300); only with `default`."}
                },
                "required": ["question"]
            }),
            // Session: it changes nothing the operator owns and reads nothing off disk; it
            // interrupts a person. Declaring `Read` would be the under-declaration a tool set
            // with no word for this makes.
            Access::Session,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(text) = args.get("question").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "ask_user_question needs a question",
                "call `ask_user_question` again with `question` set to what you need to \
                 know, in words a person can answer without reading the transcript.",
            );
        };
        let (mut options, mut verbs) = match offered_options(args.get("options")) {
            Ok(pair) => pair,
            Err(why) => return Invocation::failed(why.clone(), why),
        };
        let mut trimmed = None;
        if options.len() > MAX_OPTIONS {
            trimmed = Some(options.len());
            options.truncate(MAX_OPTIONS);
            verbs.truncate(MAX_OPTIONS);
        }
        // Refused before anything is asked: an option whose verb the person could not type is
        // an option that promises a keystroke no door answers.
        if let Some((i, label, why)) = refused_verb(&options, &verbs) {
            return Invocation::failed(
                format!("option {i} ({label:?}) carries `{why}`"),
                format!(
                    "offer `{label}` without a verb, or give it a verb the person can type at \
                     their own head - a `/` line this daemon answers, as `/queue approve \
                     ENTRY-ID`. A bare prompt or a verb nothing answers is refused here, and \
                     nothing was asked."
                ),
            );
        }

        let default = match args.get("default").and_then(|v| v.as_str()) {
            None => None,
            Some(d) => match options.iter().position(|o| o.trim() == d.trim()) {
                Some(i) => Some(i),
                None => {
                    return Invocation::failed(
                        format!("the default {d:?} is not one of the options offered"),
                        "call `ask_user_question` again with `default` set to one of \
                         `options`, word for word, or without `default`.",
                    );
                }
            },
        };
        let timeout = args.get("timeout_s").and_then(|v| v.as_u64());
        if timeout.is_some() && default.is_none() {
            return Invocation::failed(
                "`timeout_s` was given without a `default`",
                "a timeout is how long to wait before the default is taken; give \
                 `default` too, or drop `timeout_s` to wait for a person.",
            );
        }
        let q = Question {
            text: text.to_string(),
            options: options.clone(),
            verbs,
            because: args
                .get("because")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            default,
            timeout: default.map(|_| {
                timeout.map_or(DEFAULT_TIMEOUT, |t| {
                    std::time::Duration::from_secs(t.clamp(MIN_TIMEOUT_S, MAX_TIMEOUT_S))
                })
            }),
        };
        ctx.progress("waiting for a person to answer");

        let mut inv = match self.questioner.ask(&q) {
            Err(e @ (AskError::Expired(_) | AskError::NoHead(_)))
                if let (Some(d), Some(waited)) = (q.default, q.timeout)
                    && let Some(logged) = self.questioner.defaulted(&q, waited) =>
            {
                defaulted(&q, d, &e, &logged)
            }
            Err(e) => {
                let mut body = format!("question: {}\n", q.text);
                if !q.options.is_empty() {
                    body.push_str(&format!("options offered: {}\n", q.options.join(" | ")));
                }
                body.push_str(&e.to_string());
                if matches!(e, AskError::Expired(_)) {
                    body.push_str(&todo_offer(&q));
                }
                Invocation {
                    outcome: e.outcome(),
                    payload: body,
                    notes: vec![],
                    edits: Vec::new(),
                    needs_in_view: Vec::new(),
                    media: None,
                }
            }
            Ok((a, by)) => {
                let mut inv = accept(&q, a, by);
                // The run the person's keystroke caused, said as what it was. Read from the
                // questioner, because the choice and the door are the daemon's, not this tool's.
                if let Some(said) = self.questioner.take_verb_run() {
                    inv = inv.with_note(said);
                }
                inv
            }
        };
        if let Some(n) = trimmed {
            inv = inv.with_note(format!(
                "{n} options were offered and only the first {MAX_OPTIONS} were shown; a \
                 question with more choices than that is two questions"
            ));
        }
        inv
    }
}

/// The way out of a question nobody answered in time: the question goes on the board as
/// a row waiting on the operator, the same words and options, as the exact call, and the
/// rest of the plan keeps going. `todos` adds a row and removes none, so it is safe.
pub(crate) fn todo_offer(q: &Question) -> String {
    let json = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    let title: String = q.text.chars().take(135).collect();
    let options: Vec<String> = q.options.iter().map(|o| json(o)).collect();
    let too_few = if q.options.len() < 2 {
        " (a row waiting on the operator needs at least two options — add them)"
    } else {
        ""
    };
    format!(
        "\nTo keep working instead of waiting, put it on the board as a row that waits on the \
         operator{too_few} — `todo_write` with:\n{{\"todos\": [{{\"content\": {}, \"status\": \
         \"pending\", \"needs\": [{{\"kind\": \"operator\", \"question\": {}, \"options\": [{}]}}]}}]}}\n\
         then go on with what does not need the answer; theirs reaches you when they give it.",
        json(&title),
        json(&q.text),
        options.join(", ")
    )
}

/// The options as the model offered them: each a bare string, or an object with a `label` and
/// the `verb` a person's choice of it runs. The two lists come back side by side, so an option
/// with no verb holds its place rather than shifting every index after it.
pub(crate) fn offered_options(
    v: Option<&Value>,
) -> Result<(Vec<String>, Vec<Option<String>>), String> {
    let Some(items) = v.and_then(|v| v.as_array()) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut labels = Vec::new();
    let mut verbs = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if let Some(s) = item.as_str() {
            labels.push(s.to_string());
            verbs.push(None);
            continue;
        }
        let Some(obj) = item.as_object() else {
            return Err(format!(
                "option {i} is neither a string nor an object with a `label`, so it is not an \
                 option"
            ));
        };
        let Some(label) = obj.get("label").and_then(|l| l.as_str()) else {
            return Err(format!(
                "option {i} carries no `label`, and a verb nobody can read is not an answer \
                 offered"
            ));
        };
        let verb = obj.get("verb").and_then(|v| v.as_str()).map(str::to_string);
        labels.push(label.to_string());
        verbs.push(verb);
    }
    Ok((labels, verbs))
}

/// The first option whose verb a person could not type, with the sentence naming what is wrong:
/// not a `/` line, a bare prompt with no verb in it, or a line with no verb word. An option
/// with no verb at all is always fine.
fn refused_verb(options: &[String], verbs: &[Option<String>]) -> Option<(usize, String, String)> {
    for (i, verb) in verbs.iter().enumerate() {
        let Some(verb) = verb.as_deref() else {
            continue;
        };
        let line = verb.trim();
        let label = options.get(i).cloned().unwrap_or_default();
        let why = if line.is_empty() {
            "an empty verb"
        } else if line.contains('\n') {
            "a verb spanning more than one line"
        } else if !line.starts_with('/') {
            "a verb that is not a `/` line"
        } else if line
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .is_none()
        {
            "a `/` with no verb after it"
        } else {
            continue;
        };
        return Some((i, label, why.to_string()));
    }
    None
}

/// The model's own default, taken - said to be the model's, never the person's.
fn defaulted(q: &Question, d: usize, why: &AskError, logged: &str) -> Invocation {
    let chosen = &q.options[d];
    let when = match why {
        AskError::NoHead(_) => "nobody is attached to answer".to_string(),
        _ => format!(
            "nobody answered within {}s",
            q.timeout.unwrap_or_default().as_secs()
        ),
    };
    Invocation::ok(format!(
        "question: {}\n{when}, so YOUR default was taken: \"{chosen}\". This is not the \
         operator's answer — nobody gave one. Proceed on it, and keep it easy to undo: \
         the operator reviews it later.\nlogged: {logged}",
        q.text
    ))
    .with_note(
        "the default is the model's own choice, attributed to no person: do not report it \
         as something the operator decided.",
    )
}

/// Turn an answer into a result, refusing every shape that would attribute something to
/// nobody or reinterpret what a person said. An abstention is the one answer that is not
/// `Ok`: it is `Abstained`, not `not_run`, which is what silence and a malformed answer get.
fn accept(q: &Question, a: QuestionAnswer, by: String) -> Invocation {
    let refuse = |e: AskError| Invocation {
        outcome: e.outcome(),
        payload: format!("question: {}\n{e}", q.text),
        notes: vec![],
        edits: Vec::new(),
        needs_in_view: Vec::new(),
        media: None,
    };
    if by.trim().is_empty() {
        return refuse(AskError::Anonymous);
    }
    if let Err(e) = a.validate(q.options.len()) {
        return refuse(e);
    }
    let mut body = format!("question: {}\n{by} ", q.text);
    body.push_str(a.render(q).trim_start());
    if a.abstain {
        body.push_str(&format!(
            "{by} was asked and chose not to decide. This is an answer, not silence and \
             not an empty answer: they will not decide, so proceed and state the \
             assumption you proceed on."
        ));
        return Invocation {
            outcome: ToolOutcome::Abstained {
                reason: format!(
                    "{by} abstained: they will not decide, so proceed and state the \
                     assumption you proceed on."
                ),
            },
            payload: body,
            notes: vec![],
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        }
        .with_note(format!(
            "the abstention is attributed to {by} and is theirs, not the harness's \
             inference: do not read it as one of the options."
        ));
    }
    Invocation::ok(body).with_note(format!(
        "this answer is attributed to {by}; it is what they said, not what the harness \
         inferred. A note qualifies the option it came with — do not read it as a \
         separate instruction."
    ))
}

#[cfg(any(test, feature = "testing"))]
pub use scripted::ScriptedQuestioner;

#[cfg(any(test, feature = "testing"))]
mod scripted {
    use super::*;

    /// A questioner that answers from a script. Every case is a
    /// constructor, and none of them needs a head, a socket or a person.
    pub struct ScriptedQuestioner(pub Result<(QuestionAnswer, String), AskError>);

    impl ScriptedQuestioner {
        /// The opencode case: a typed sentence, and a real answer.
        pub fn free(by: &str, text: &str) -> Self {
            ScriptedQuestioner(Ok((QuestionAnswer::free(text), by.into())))
        }

        /// The Claude Code case: one keystroke.
        pub fn choosing(by: &str, option: usize) -> Self {
            ScriptedQuestioner(Ok((QuestionAnswer::choosing(option), by.into())))
        }

        /// The third kind of answer: a choice and a qualification on it.
        pub fn choosing_with_note(by: &str, option: usize, note: &str) -> Self {
            ScriptedQuestioner(Ok((
                QuestionAnswer::choosing(option).with_note(note),
                by.into(),
            )))
        }

        /// The fourth thing, and an answer. The person was reached and said they
        /// are not answering this one.
        pub fn abstaining(by: &str) -> Self {
            ScriptedQuestioner(Ok((QuestionAnswer::abstaining(), by.into())))
        }

        /// Two claims in one frame, which is refused rather than halved.
        pub fn abstaining_and_answering(by: &str) -> Self {
            ScriptedQuestioner(Ok((
                QuestionAnswer {
                    abstain: true,
                    free: Some("go with b".into()),
                    ..Default::default()
                },
                by.into(),
            )))
        }

        pub fn anonymous() -> Self {
            ScriptedQuestioner(Ok((QuestionAnswer::free("go with b"), String::new())))
        }

        pub fn nonconforming(by: &str, option: usize) -> Self {
            ScriptedQuestioner(Ok((QuestionAnswer::choosing(option), by.into())))
        }

        pub fn empty(by: &str) -> Self {
            ScriptedQuestioner(Ok((QuestionAnswer::default(), by.into())))
        }

        pub fn note_only(by: &str, note: &str) -> Self {
            ScriptedQuestioner(Ok((
                QuestionAnswer {
                    note: Some(note.into()),
                    ..Default::default()
                },
                by.into(),
            )))
        }

        pub fn silent() -> Self {
            ScriptedQuestioner(Err(AskError::Expired(
                "the question was posted to the attached head and nobody answered before \
                 the deadline, so NOBODY has answered it. A deadline passing is not a \
                 decision, not a declining, and not a `chat later`: the question is still \
                 open."
                    .into(),
            )))
        }
    }

    impl Questioner for ScriptedQuestioner {
        fn ask(&self, _q: &Question) -> Result<(QuestionAnswer, String), AskError> {
            self.0.clone()
        }

        fn describe(&self) -> String {
            "scripted".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::result::{Envelope, Propagation, propagate};
    use std::sync::{Arc, Mutex};

    fn ask(q: Arc<dyn Questioner>, args: &str) -> crate::result::ToolResult {
        let mut h = crate::testing::harness();
        h.rt.registry
            .register(Box::new(AskUserQuestion::new(q)))
            .expect("registers");
        h.call("ask_user_question", args)
    }

    const Q: &str = r#"{"question":"which approach?","options":["a","b"]}"#;

    /// A silence whose default has somewhere to be logged.
    struct Logged(ScriptedQuestioner);

    impl Questioner for Logged {
        fn ask(&self, q: &Question) -> Result<(QuestionAnswer, String), AskError> {
            self.0.ask(q)
        }
        fn describe(&self) -> String {
            "logged".into()
        }
        fn defaulted(&self, q: &Question, waited: std::time::Duration) -> Option<String> {
            Some(format!(
                "LOGGED {} after {}s",
                q.options[q.default?],
                waited.as_secs()
            ))
        }
    }

    const QD: &str =
        r#"{"question":"which approach?","options":["a","b"],"default":"b","timeout_s":45}"#;

    /// A default is taken on silence, and said to be the model's - the operator: *"for
    /// select tool allow model to give default and timeout so if im away it can proceed"*.
    #[test]
    fn a_default_is_taken_on_silence_and_is_nobodys_answer() {
        let r = ask(Arc::new(Logged(ScriptedQuestioner::silent())), QD);
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{}", r.render());
        let text = r.render();
        assert!(text.contains("YOUR default was taken: \"b\""), "{text}");
        assert!(text.contains("not the operator's answer"), "{text}");
        assert!(
            text.contains("LOGGED b after 45s"),
            "where it was logged: {text}"
        );
    }

    /// With no head attached at all, the same: nobody can answer, so the default is taken.
    #[test]
    fn a_default_is_taken_when_nobody_is_attached() {
        let r = ask(
            Arc::new(Logged(ScriptedQuestioner(Err(AskError::NoHead(
                "none".into(),
            ))))),
            QD,
        );
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{}", r.render());
        assert!(r.render().contains("nobody is attached"), "{}", r.render());
    }

    /// Unlogged, it is not taken: a decision nobody can review is not one to make.
    #[test]
    fn a_default_with_nowhere_to_be_logged_is_not_taken() {
        let r = ask(Arc::new(ScriptedQuestioner::silent()), QD);
        assert!(
            matches!(r.outcome, ToolOutcome::NotRun { .. }),
            "{}",
            r.render()
        );
    }

    /// An interrupt is not silence: the operator was there, so the default is not taken.
    #[test]
    fn an_interrupt_does_not_take_the_default() {
        let r = ask(
            Arc::new(Logged(ScriptedQuestioner(Err(AskError::Unanswered(
                "cancelled".into(),
            ))))),
            QD,
        );
        assert!(
            matches!(r.outcome, ToolOutcome::NotRun { .. }),
            "{}",
            r.render()
        );
    }

    /// A question nobody answered offers the way out: it comes back with the `todo_write`
    /// call that puts it on the board as a row waiting on the operator, the same question
    /// and options, so the model can go on.
    #[test]
    fn an_expired_question_offers_to_become_a_row_waiting_on_the_operator() {
        let r = ask(Arc::new(ScriptedQuestioner::silent()), Q);
        assert!(
            matches!(r.outcome, ToolOutcome::NotRun { .. }),
            "still nobody's answer"
        );
        let text = r.render();
        assert!(text.contains("todo_write"), "{text}");
        assert!(text.contains(r#""kind": "operator""#), "{text}");
        assert!(text.contains(r#""question": "which approach?""#), "{text}");
        assert!(text.contains(r#""options": ["a", "b"]"#), "{text}");
        // An interrupt is the operator being there: no offer.
        let r = ask(
            Arc::new(ScriptedQuestioner(Err(AskError::Unanswered(
                "cancelled".into(),
            )))),
            Q,
        );
        assert!(!r.render().contains("todo_write"), "{}", r.render());
    }

    /// The default must be one of the options, and a timeout needs a default.
    #[test]
    fn a_default_must_be_offered_and_a_timeout_needs_one() {
        let q = Arc::new(Logged(ScriptedQuestioner::silent()));
        let r = ask(
            q.clone(),
            r#"{"question":"q?","options":["a","b"],"default":"c"}"#,
        );
        assert!(
            r.render().contains("not one of the options"),
            "{}",
            r.render()
        );
        let r = ask(q, r#"{"question":"q?","options":["a","b"],"timeout_s":40}"#);
        assert!(r.render().contains("without a `default`"), "{}", r.render());
    }

    /// The timeout is held to its bounds, and is 300s when not given.
    #[test]
    fn the_timeout_is_bounded_and_has_its_own_default() {
        let q = Arc::new(Logged(ScriptedQuestioner::silent()));
        let r = ask(
            q.clone(),
            r#"{"question":"q?","options":["a","b"],"default":"a","timeout_s":1}"#,
        );
        assert!(r.render().contains("after 30s"), "{}", r.render());
        let r = ask(q, r#"{"question":"q?","options":["a","b"],"default":"a"}"#);
        assert!(r.render().contains("after 300s"), "{}", r.render());
    }

    #[test]
    fn no_head_is_not_run_and_never_a_default() {
        let r = ask(Arc::new(Headless), Q);
        assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }), "{r:?}");
        let out = r.render();
        assert_eq!(Envelope::classify(&out), Some("TOOL_ERROR"));
        assert!(out.contains("NOBODY was asked"), "{out}");
        assert!(
            !out.to_lowercase().contains("best judg"),
            "the survey's failure, reproduced: {out}"
        );
        assert!(!r.is_grounded());
    }

    #[test]
    fn nobody_answering_is_not_a_declining() {
        let r = ask(Arc::new(ScriptedQuestioner::silent()), Q);
        assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }));
        assert!(r.render().contains("still open"), "{}", r.render());
    }

    #[test]
    fn an_answer_with_nobody_behind_it_is_refused() {
        let r = ask(Arc::new(ScriptedQuestioner::anonymous()), Q);
        assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }));
        assert!(r.render().contains("no answerer"), "{}", r.render());
    }

    #[test]
    fn an_answer_choosing_an_option_nobody_offered_is_refused() {
        let r = ask(
            Arc::new(ScriptedQuestioner::nonconforming("deadtrickster", 7)),
            Q,
        );
        assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }));
        let out = r.render();
        assert!(out.contains("NOBODY has answered"), "{out}");
        assert!(out.contains("only 2 option"), "{out}");
    }

    // ---- the four things, together -------------------------------

    #[test]
    fn d10_one_keystroke_is_an_answer() {
        let r = ask(
            Arc::new(ScriptedQuestioner::choosing("deadtrickster", 1)),
            Q,
        );
        assert_eq!(r.outcome, ToolOutcome::Ok);
        let out = r.render();
        assert!(out.contains("chose option 1: b"), "{out}");
        assert!(out.contains("attributed to deadtrickster"), "{out}");
    }

    #[test]
    fn d10_a_note_stays_attached_to_the_option_it_qualifies() {
        // The load-bearing half of "option B, but only for the CUDA box" is WHICH
        // option it qualifies. Folding the note into free text loses that, which is
        // why they are two fields.
        let r = ask(
            Arc::new(ScriptedQuestioner::choosing_with_note(
                "deadtrickster",
                1,
                "only for the CUDA box",
            )),
            Q,
        );
        assert_eq!(r.outcome, ToolOutcome::Ok);
        let out = r.render();
        assert!(out.contains("chose option 1: b"), "{out}");
        assert!(
            out.contains("with the note: only for the CUDA box"),
            "{out}"
        );
        assert!(out.contains("qualifies the option it came with"), "{out}");
        // Both halves, and the person's name on the whole of it: what reaches the model says
        // which choice, what the note was, and whose it is - a note that arrived unattributed
        // reads as the harness's own reasoning.
        assert!(
            out.contains("deadtrickster chose option 1: b"),
            "the choice is not attributed to the person beside the note: {out}"
        );
    }

    #[test]
    fn d10_free_text_is_a_first_class_answer_and_not_a_chat_later() {
        let r = ask(
            Arc::new(ScriptedQuestioner::free(
                "deadtrickster",
                "neither — split it in two",
            )),
            Q,
        );
        assert_eq!(
            r.outcome,
            ToolOutcome::Ok,
            "a typed answer answers the question; it does not defer it"
        );
        assert!(r.render().contains("split it in two"), "{}", r.render());
        // The words are the person's and are attributed to them: a free answer that
        // arrived as prose the model could mistake for its own reasoning would be
        // the same defect as an unattributed note.
        assert!(
            r.render().contains("deadtrickster and said: neither"),
            "{}",
            r.render()
        );
    }

    // ---- the fourth shape: abstention ----------------------------------

    #[test]
    fn an_abstention_is_an_answer_and_is_not_permission_to_proceed() {
        let r = ask(Arc::new(ScriptedQuestioner::abstaining("deadtrickster")), Q);
        // Not `Ok`. The person did not answer, so a caller that read `Ok` would
        // be reading an answer nobody gave.
        assert!(
            matches!(r.outcome, ToolOutcome::Abstained { .. }),
            "an abstention must not be Ok: {r:?}"
        );
        let out = r.render();
        assert!(out.contains("deadtrickster"), "{out}");
        assert!(out.contains("abstained"), "{out}");
        // The same rule as an operator wait on a `todo_write` row - an abstention
        // is an answer, and the model proceeds on an assumption it states.
        assert!(
            out.contains("proceed and state the assumption you proceed on"),
            "{out}"
        );
        // The envelope says the same thing the outcome does: no result, rather than
        // an error or a body to build on.
        assert_eq!(Envelope::classify(&out), Some("NO_RESULT"), "{out}");
        assert!(!r.is_grounded());
        // And a caller whose only call abstained cannot report `Ok`.
        assert!(matches!(
            propagate(&[r.outcome]),
            Propagation::Must(ToolOutcome::Abstained { .. })
        ));
    }

    /// The distinction this half exists for, in one test: three ways a question
    /// ends without an answer, and no two of them read alike.
    #[test]
    fn an_abstention_is_told_apart_from_silence_and_from_an_empty_answer() {
        let silence = ask(Arc::new(ScriptedQuestioner::silent()), Q);
        let empty = ask(Arc::new(ScriptedQuestioner::empty("deadtrickster")), Q);
        let abstained = ask(Arc::new(ScriptedQuestioner::abstaining("deadtrickster")), Q);
        let free = ask(
            Arc::new(ScriptedQuestioner::free("deadtrickster", "go with b")),
            Q,
        );

        // Silence is nobody answering, and it says so.
        assert!(matches!(silence.outcome, ToolOutcome::NotRun { .. }));
        assert!(
            silence.render().contains("nobody answered"),
            "{}",
            silence.render()
        );
        // An empty answer is somebody saying nothing, which is not a decision
        // either - and it is refused rather than promoted to a shrug.
        assert!(matches!(empty.outcome, ToolOutcome::NotRun { .. }));
        assert!(empty.render().contains("not a shrug"), "{}", empty.render());
        // An abstention is a decision, so it is the one that is not `not_run`.
        assert!(matches!(abstained.outcome, ToolOutcome::Abstained { .. }));
        // And the free answer is an answer, `Ok`, with words in it.
        assert_eq!(free.outcome, ToolOutcome::Ok);

        // Pairwise: the four outcomes are four classes, and the four bodies are four
        // sentences. A model that could not tell them apart could not act on any.
        let bodies: Vec<String> = [&silence, &empty, &abstained, &free]
            .iter()
            .map(|r| r.render())
            .collect();
        for (i, a) in bodies.iter().enumerate() {
            for (j, b) in bodies.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b, "two of the four end the same way");
                }
            }
        }
        assert!(
            !abstained.render().contains("nobody answered"),
            "an abstention is not silence: {}",
            abstained.render()
        );
        assert!(
            !abstained.render().contains("not a shrug"),
            "an abstention is not an empty answer: {}",
            abstained.render()
        );
    }

    #[test]
    fn an_abstention_that_also_answers_is_refused_rather_than_halved() {
        let r = ask(
            Arc::new(ScriptedQuestioner::abstaining_and_answering(
                "deadtrickster",
            )),
            Q,
        );
        assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }), "{r:?}");
        let out = r.render();
        assert!(out.contains("NOBODY has answered"), "{out}");
        assert!(out.contains("Nobody's answer is both"), "{out}");
    }

    #[test]
    fn an_abstention_needs_no_ladder_and_is_valid_against_an_open_question() {
        // An abstention is not about the choices, so a question that offered none
        // can still be abstained from.
        let r = ask(
            Arc::new(ScriptedQuestioner::abstaining("deadtrickster")),
            r#"{"question":"which approach?"}"#,
        );
        assert!(matches!(r.outcome, ToolOutcome::Abstained { .. }), "{r:?}");
    }

    #[test]
    fn d10_an_empty_answer_is_not_a_shrug_the_harness_may_read() {
        let r = ask(Arc::new(ScriptedQuestioner::empty("deadtrickster")), Q);
        assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }), "{r:?}");
        assert!(r.render().contains("not a shrug"), "{}", r.render());
    }

    #[test]
    fn d10_a_note_qualifying_nothing_is_not_promoted_to_free_text() {
        let r = ask(
            Arc::new(ScriptedQuestioner::note_only("deadtrickster", "hmm, maybe")),
            Q,
        );
        assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }), "{r:?}");
        assert!(
            r.render().contains("deciding what a person meant"),
            "{}",
            r.render()
        );
    }

    #[test]
    fn an_open_question_is_answered_by_free_text_alone() {
        let r = ask(
            Arc::new(ScriptedQuestioner::free(
                "deadtrickster",
                "use the second one",
            )),
            r#"{"question":"which approach?"}"#,
        );
        assert_eq!(r.outcome, ToolOutcome::Ok);
    }

    #[test]
    fn the_answer_vocabulary_round_trips_on_the_wire() {
        // `ClientFrame::AnswerQuestion` carries exactly this, so a field that does
        // not survive serde is a field a head cannot send.
        let a = QuestionAnswer::choosing(1).with_note("only for the CUDA box");
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<QuestionAnswer>(&json).unwrap(), a);
        // Absent fields are absent, not null: a head that chose an option sends
        // three keys, not five.
        assert!(!json.contains("free"), "{json}");
        let free = QuestionAnswer::free("split it");
        let j2 = serde_json::to_string(&free).unwrap();
        assert!(!j2.contains("option") && !j2.contains("note"), "{j2}");
        // An abstention is its own bytes, and an answer that is not one does not
        // carry the field at all - so every frame from before it existed is
        // byte-identical.
        let abstain = QuestionAnswer::abstaining();
        let j3 = serde_json::to_string(&abstain).unwrap();
        assert_eq!(j3, r#"{"abstain":true}"#, "{j3}");
        assert_eq!(
            serde_json::from_str::<QuestionAnswer>(&j3).unwrap(),
            abstain
        );
        assert!(!json.contains("abstain"), "{json}");
    }

    #[test]
    fn validation_is_the_only_door_and_it_is_not_a_repair() {
        // Two options offered.
        assert!(QuestionAnswer::choosing(0).validate(2).is_ok());
        assert!(QuestionAnswer::free("x").validate(2).is_ok());
        assert!(
            QuestionAnswer::choosing(1)
                .with_note("y")
                .validate(2)
                .is_ok()
        );
        assert!(QuestionAnswer::abstaining().validate(2).is_ok());
        assert_eq!(
            QuestionAnswer::choosing(2).validate(2),
            Err(AskError::Nonconforming {
                chose: 2,
                offered: 2
            })
        );
        assert_eq!(QuestionAnswer::default().validate(2), Err(AskError::Empty));
        assert_eq!(
            QuestionAnswer {
                note: Some("m".into()),
                ..Default::default()
            }
            .validate(2),
            Err(AskError::NoteQualifiesNothing)
        );
        assert_eq!(
            QuestionAnswer {
                abstain: true,
                free: Some("both".into()),
                ..Default::default()
            }
            .validate(2),
            Err(AskError::AbstainedAndAnswered)
        );
        // Every one of those is `not_run`. There is no repair path.
        for e in [
            AskError::Empty,
            AskError::NoteQualifiesNothing,
            AskError::AbstainedAndAnswered,
            AskError::Nonconforming {
                chose: 9,
                offered: 2,
            },
            AskError::Anonymous,
            AskError::NotAnAnswer("a permission's answer".into()),
        ] {
            assert!(matches!(e.outcome(), ToolOutcome::NotRun { .. }), "{e:?}");
        }
    }

    #[test]
    fn a_caller_whose_only_call_was_an_unanswered_ask_cannot_report_ok() {
        // The propagation, which is the reason the outcome class matters: this
        // is what stops a subagent turning "nobody answered" into a result.
        let r = ask(Arc::new(Headless), Q);
        assert!(matches!(
            propagate(&[r.outcome]),
            Propagation::Must(ToolOutcome::Failed { .. })
        ));
    }

    #[test]
    fn the_description_says_how_to_use_it_and_nothing_about_the_operator() {
        let s = AskUserQuestion::new(Arc::new(Headless)).schema();
        assert_eq!(crate::schema::lint_description(&s.description), vec![]);
        assert!(s.description.len() < 800, "{} bytes", s.description.len());
    }

    /// The model reads this text and nothing else, so every shape a person can
    /// answer in has to be in it - including the one that is not permission.
    #[test]
    fn the_description_names_every_way_a_person_can_answer() {
        let s = AskUserQuestion::new(Arc::new(Headless)).schema();
        let d = &s.description;
        for (what, needle) in [
            ("a choice", "a choice"),
            ("a note on that choice", "a choice with their note"),
            ("their own words", "words of their own"),
            ("an abstention", "abstention"),
        ] {
            assert!(d.contains(needle), "the description omits {what}: {d}");
        }
        // The one rule for an abstention, the same one `todo_write`'s operator
        // wait states - an answer that unblocks, with the assumption said.
        assert!(
            d.contains(
                "abstention is an answer: they will not decide, so proceed and state the \
                        assumption you proceed on"
            ),
            "{d}"
        );
        // The two absences stay named too, because they are what a model will see
        // most often and must not read as a default.
        assert!(d.contains("If nobody is attached"), "{d}");
        assert!(d.contains("never a default"), "{d}");
    }

    /// The person can always answer in their own words, whatever options the model offers: the
    /// card carries the head's own Reply… row, so the model is told to offer only real options and
    /// never a fake "Other".
    #[test]
    fn the_description_says_a_person_can_always_reply_freely() {
        let s = AskUserQuestion::new(Arc::new(Headless)).schema();
        let d = &s.description;
        assert!(
            d.contains("always reply freely"),
            "the model is not told a free reply is always offered: {d}"
        );
        assert!(
            d.contains("offer only real options"),
            "the model is not told to offer only real options: {d}"
        );
    }

    /// The question as the questioner saw it, and the run it says the answer caused. The one
    /// fixture that can tell an option's verb from its label, and tell a run the person caused
    /// from a default the model took.
    struct Watched {
        inner: ScriptedQuestioner,
        shown: Arc<Mutex<Option<Question>>>,
        ran: Option<String>,
    }

    impl Watched {
        fn new(answer: Result<(QuestionAnswer, String), AskError>, ran: Option<&str>) -> Watched {
            Watched {
                inner: ScriptedQuestioner(answer),
                shown: Arc::new(Mutex::new(None)),
                ran: ran.map(str::to_string),
            }
        }

        fn asked(&self) -> Option<Question> {
            self.shown.lock().unwrap().clone()
        }
    }

    impl Questioner for Watched {
        fn ask(&self, q: &Question) -> Result<(QuestionAnswer, String), AskError> {
            *self.shown.lock().unwrap() = Some(q.clone());
            self.inner.ask(q)
        }

        fn describe(&self) -> String {
            "watched".into()
        }

        /// Somewhere for a taken default to be logged, so the silence path can be taken at all:
        /// what the test asks is whether the run is then reported.
        fn defaulted(&self, q: &Question, waited: std::time::Duration) -> Option<String> {
            Some(format!(
                "LOGGED {} after {}s",
                q.options[q.default?],
                waited.as_secs()
            ))
        }

        fn take_verb_run(&self) -> Option<String> {
            self.ran.clone()
        }
    }

    /// An option is a string or `{label, verb}`, and the verb travels beside its label: the
    /// answer stays an index, so nothing on the wire has to know about verbs at all.
    #[test]
    fn an_option_carries_a_verb_beside_its_label_without_moving_the_indexes() {
        let w = Arc::new(Watched::new(
            Ok((QuestionAnswer::choosing(0), "deadtrickster".into())),
            None,
        ));
        let r = ask(
            w.clone(),
            r#"{"question":"land it?","options":["Leave it parked",{"label":"Approve it now","verb":"/queue approve m-1"}]}"#,
        );
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{}", r.render());
        let q = w.asked().expect("the question was asked");
        assert_eq!(q.options, vec!["Leave it parked", "Approve it now"]);
        assert_eq!(q.verbs, vec![None, Some("/queue approve m-1".into())]);
        assert_eq!(q.verb(0), None);
        assert_eq!(q.verb(1), Some("/queue approve m-1"));
        assert_eq!(
            q.verb(7),
            None,
            "a verb list shorter than the options is not a panic"
        );
    }

    /// A verb the person could not type is refused before anything is asked: an option that
    /// promises a keystroke and does not deliver one is worse than an option with no verb.
    #[test]
    fn an_option_whose_verb_is_no_slash_line_is_refused_naming_the_option() {
        for (verb, needle) in [
            ("approve it now", "not a `/` line"),
            ("/", "no verb after it"),
            ("", "empty verb"),
            ("/queue approve m-1\nand then this", "more than one line"),
        ] {
            let w = Arc::new(Watched::new(
                Ok((QuestionAnswer::choosing(1), "deadtrickster".into())),
                None,
            ));
            let r = ask(
                w.clone(),
                &format!(
                    r#"{{"question":"land it?","options":["a",{{"label":"Approve it","verb":{}}}]}}"#,
                    serde_json::to_string(verb).unwrap()
                ),
            );
            assert!(
                matches!(r.outcome, ToolOutcome::Failed { .. }),
                "`{verb}`: {}",
                r.render()
            );
            let text = r.render();
            assert!(
                text.contains("Approve it"),
                "`{verb}` names no option: {text}"
            );
            assert!(text.contains(needle), "`{verb}`: {text}");
            assert!(w.asked().is_none(), "`{verb}` was asked anyway");
        }
    }

    /// The options schema is a union of two shapes spelled the way every provider takes it:
    /// `anyOf`, never `oneOf` - Gemini's schema refuses `oneOf` by name, and this tool is seated
    /// on every session, so the spelling broke every round on a Gemini session (the review).
    #[test]
    fn the_options_schema_admits_both_shapes_through_anyof_never_oneof() {
        let w = Arc::new(Watched::new(
            Ok((QuestionAnswer::choosing(1), "deadtrickster".into())),
            None,
        ));
        let s = AskUserQuestion::new(w).schema();
        let text = s.parameters.to_string();
        assert!(text.contains("\"anyOf\""), "{text}");
        assert!(!text.contains("\"oneOf\""), "{text}");
        let items = &s.parameters["properties"]["options"]["items"];
        let shapes = items["anyOf"].as_array().expect("the union of shapes");
        assert_eq!(shapes.len(), 2, "{shapes:?}");
        assert_eq!(shapes[0]["type"], "string");
        assert_eq!(shapes[1]["type"], "object");
        assert_eq!(shapes[1]["properties"]["label"]["type"], "string");
        assert_eq!(shapes[1]["properties"]["verb"]["type"], "string");
    }

    /// The run the person's keystroke caused reaches the model, said as theirs: the bug was an
    /// option that looked like a button and did nothing, and the model must not re-ask it or
    /// claim it.
    #[test]
    fn the_payload_says_what_their_choice_ran() {
        let r = ask(
            Arc::new(Watched::new(
                Ok((QuestionAnswer::choosing(1), "deadtrickster".into())),
                Some(
                    "their keystroke: `/queue approve m-1` is queued as their own command - \
                     their act and not yours",
                ),
            )),
            r#"{"question":"land it?","options":["a","Approve it now"]}"#,
        );
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{}", r.render());
        let text = r.render();
        assert!(text.contains("chose option 1"), "{text}");
        assert!(text.contains("/queue approve m-1"), "{text}");
        assert!(text.contains("their act and not yours"), "{text}");
    }

    /// A default taken on silence is the model's own choice, so there is no keystroke and no
    /// run: the door that would have reported one is never even read.
    #[test]
    fn a_default_taken_on_silence_reports_no_run() {
        let w = Arc::new(Watched {
            inner: ScriptedQuestioner::silent(),
            shown: Arc::new(Mutex::new(None)),
            ran: Some("SHOULD NOT BE SAID: `/queue approve m-1` ran".into()),
        });
        let r = ask(
            w,
            r#"{"question":"land it?","options":["a","Approve it now"],"default":"Approve it now","timeout_s":45}"#,
        );
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{}", r.render());
        let text = r.render();
        assert!(text.contains("YOUR default was taken"), "{text}");
        assert!(!text.contains("SHOULD NOT BE SAID"), "{text}");
    }
}
