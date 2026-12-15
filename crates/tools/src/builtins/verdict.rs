//! `review_verdict`: the door a reviewer hands its verdict in through. A gatekeeper child owns
//! no queue state: it reports one, and the daemon writes it onto the entry's row. The desk
//! ([`ReviewDesk`]) is one `Arc` for the daemon, so the child and the queue hold the same one.

use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::gatekeeper::{
    Decision, LookedAt, ReviewRequest, Submission, TestAnswer, TestVerdict, Verdict,
};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The name of the tool, in one place - the seat lists it, the schema answers it, and the
/// tests spell it. A tool whose name is written twice is a tool one of the two can rename.
pub const TOOL: &str = "review_verdict";

/// One review in flight: the child making it, the entry it is about, and the request it was asked
/// with. `req` is kept because that is what a `Verdict` is joined to; the child never sees it.
struct Open {
    /// The session that OPENED this review, and the only one that may close it: the desk is one
    /// `Arc` for the daemon, so an unscoped pass would prune a review it never opened.
    host: String,
    /// The reviewer's session id - the handle the queue's session started it under.
    child: String,
    entry_id: String,
    req: ReviewRequest,
    /// What the reviewer handed in, once it has. `None` while it is still making up its
    /// mind; `Some` from the moment of the call, and the pass takes it to write the row.
    handed: Option<Submission>,
}

/// The desk: who is reviewing what, and what they have handed in. One per daemon, shared with
/// every session's tool; each method is a short critical section over one `Mutex`, because the
/// queue's session and each reviewer run on their own threads.
#[derive(Default)]
pub struct ReviewDesk {
    inner: Mutex<Vec<Open>>,
}

impl ReviewDesk {
    pub fn new() -> Self {
        Self::default()
    }

    /// The queue's act: this child is reviewing this entry. Called once, by the session that
    /// started the child, with the handle it started it under. `host` is that session, and it is
    /// what makes the review the opener's to close ([`ReviewDesk::keep`]).
    pub fn opened(&self, host: &str, child: &str, entry_id: &str, req: ReviewRequest) {
        let mut open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        open.push(Open {
            host: host.to_string(),
            child: child.to_string(),
            entry_id: entry_id.to_string(),
            req,
            handed: None,
        });
    }

    /// The reviewer's act: here is my verdict. `Ok` is the verdict rendered back, so the child sees
    /// what it handed in; `Err` is a refusal written for a model, and nothing is recorded on any of
    /// its arms.
    pub fn submit(&self, from: &str, said: Submission) -> Result<Verdict, String> {
        let mut open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(row) = open.iter_mut().find(|o| o.child == from) else {
            return Err(format!(
                "nothing was handed in: `{from}` is not reviewing an entry of the merge queue. \
                 `{TOOL}` is the reviewer's own door and it is open only to a gatekeeper child \
                 that the review queue's session started for an entry waiting for a verdict — a \
                 session that was never asked has nothing to hand in, and a review whose verdict \
                 is already in is closed. No verdict was recorded and no row was written."
            ));
        };
        if row.handed.is_some() {
            return Err(format!(
                "nothing was handed in: `{from}` has already handed a verdict in for `{}` (entry \
                 `{}`). A review is judged ONCE — a second verdict is not a second judgement, and \
                 the queue has the first one. No verdict was recorded and no row was written.",
                row.req.branch, row.entry_id
            ));
        }
        // An answer about a test nobody flagged is refused here rather than dropped: a verdict that
        // misspells the key has answered nothing, and this is the last moment anyone can fix it -
        // by the time the queue reads the verdict it cannot ask the reviewer again.
        if let Some(stray) = said.test_verdicts.iter().find(|v| {
            !row.req
                .test_changes
                .changes
                .iter()
                .any(|c| c.id() == v.test)
        }) {
            let asked: Vec<String> = row
                .req
                .test_changes
                .changes
                .iter()
                .map(|c| c.id())
                .collect();
            return Err(format!(
                "nothing was handed in: `{}` is not a test this review was asked about. {}",
                stray.test,
                if asked.is_empty() {
                    "This change flagged no test, so `test_changes` has nothing to answer."
                        .to_string()
                } else {
                    format!("The tests it flagged are: {}.", asked.join(", "))
                }
            ));
        }
        let verdict = Verdict::for_request(
            &row.req,
            said.decision,
            said.reasons.clone(),
            said.looked_at.clone(),
        );
        row.handed = Some(said);
        Ok(verdict)
    }

    /// What the daemon writes next, taken so it is written exactly once: `None` for a review nobody
    /// has judged yet, or whose verdict a pass already took. The submission stays taken until the
    /// pass that wrote the row closes the review, so a second call is refused as already handed in.
    pub fn take_verdict(&self, child: &str) -> Option<Submission> {
        let mut open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        open.iter_mut()
            .find(|o| o.child == child)
            .and_then(|o| o.handed.take())
    }

    /// Whether this child has handed in a verdict no pass has taken yet: a PEEK, not a take
    /// ([`ReviewDesk::take_verdict`] is the take). A reviewer's last act is the verdict, then its
    /// turn ending, so "not alive" and "has judged" are the same two seconds.
    pub fn verdict_waiting(&self, child: &str) -> bool {
        let open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        open.iter().any(|o| o.child == child && o.handed.is_some())
    }

    /// Every review still in flight that THIS session opened, oldest first: a snapshot for the
    /// pass that walks them. Scoped to the host because the desk is the daemon's, and a session
    /// that hosts nothing must not walk or close another session's reviews.
    pub fn open(&self, host: &str) -> Vec<Review> {
        let open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        open.iter()
            .filter(|o| o.host == host)
            .map(|o| Review {
                child: o.child.clone(),
                entry_id: o.entry_id.clone(),
                req: o.req.clone(),
            })
            .collect()
    }

    /// Whether a child of ANY session is already on this entry: the guard that makes one review per
    /// entry true, which the store cannot say (a request row and an attempt in flight are the same
    /// row). Deliberately not scoped to a host: one entry has at most one review, whoever hosts it.
    pub fn is_open_for(&self, entry_id: &str) -> bool {
        let open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        open.iter().any(|o| o.entry_id == entry_id)
    }

    /// Keep exactly these reviews and close the rest, but only THIS session's: a review another
    /// session opened is left as it is. The daemon runs this pass for every session it holds, so an
    /// unscoped close would let the first pass end the review queue's review.
    pub fn keep(&self, host: &str, children: &[String]) {
        let mut open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|o| o.host != host || children.iter().any(|c| c == &o.child));
    }

    /// How many reviews are in flight - for a log line, and for a test that wants the count
    /// rather than the rows.
    pub fn len(&self) -> usize {
        let open = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        open.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One review as it stands, for the pass that owns it - see [`ReviewDesk::open`].
pub struct Review {
    /// The reviewer's session id, which is the handle `task_result` collects by.
    pub child: String,
    /// The entry it is reviewing.
    pub entry_id: String,
    /// What it was asked with: the branch and base the row names, and the framing it was given.
    pub req: ReviewRequest,
}

/// The reviewer's own tool: hand your verdict in. Registered for every session so the `gatekeeper`
/// seat resolves anywhere; what makes it usable is not the seat but [`ReviewDesk::submit`]'s
/// question, whether this session is a reviewer of an entry this daemon is waiting on.
pub struct ReviewVerdictTool {
    desk: Arc<ReviewDesk>,
    /// This session's own id, bound at open. The author of a submission is a fact about the
    /// harness the tool was seated in, never a field of the call - so a model cannot hand a
    /// verdict in as somebody else.
    who: String,
}

impl ReviewVerdictTool {
    pub fn new(desk: Arc<ReviewDesk>, who: impl Into<String>) -> Self {
        ReviewVerdictTool {
            desk,
            who: who.into(),
        }
    }
}

/// One field's worth of a list argument: a list of strings, or one string for the case a model
/// writes a single item without wrapping it. Anything else is refused by name, because a field
/// silently dropped is how a verdict comes to claim evidence it never had.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn list(args: &Value, field: &str) -> Result<Vec<String>, Invocation> {
    let Some(v) = args.get(field) else {
        return Ok(Vec::new());
    };
    let one = |s: &str| -> Vec<String> {
        let t = s.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("none") {
            // `none` is not a file called `none`, on the rule the old closing block kept: it
            // is how a reviewer says *I looked at nothing*, which is recorded as nothing.
            Vec::new()
        } else {
            vec![t.to_string()]
        }
    };
    match v {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => Ok(one(s)),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(Invocation::failed(
                        format!("`{field}` is a list of strings, and one item is not a string"),
                        format!(
                            "**nothing was handed in.** Send `{field}` as a list of strings — \
                             each item one reason, one path or one command — or leave it out."
                        ),
                    ));
                };
                out.extend(one(s));
            }
            Ok(out)
        }
        _ => Err(Invocation::failed(
            format!("`{field}` is neither a list of strings nor a string"),
            format!(
                "**nothing was handed in.** Send `{field}` as a list of strings, or as a single \
                 string when there is one — or leave it out."
            ),
        )),
    }
}

/// The `test_changes` argument: one answer per flagged test. A malformed item is refused by name
/// and never dropped - an answer that vanished reads as one never given, and the queue would park
/// a branch its reviewer did judge.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn test_verdicts(args: &Value) -> Result<Vec<TestVerdict>, Invocation> {
    let Some(v) = args.get("test_changes") else {
        return Ok(Vec::new());
    };
    // One object is accepted for the case a model answers a single test without wrapping it - the
    // same latitude `list` gives a single string.
    let items: Vec<&Value> = match v {
        Value::Null => return Ok(Vec::new()),
        Value::Object(_) => vec![v],
        Value::Array(items) => items.iter().collect(),
        _ => {
            return Err(Invocation::failed(
                "`test_changes` is neither an object nor a list of objects",
                "**nothing was handed in.** Send `test_changes` as a list of \
                 `{\"test\": \"path#name\", \"verdict\": \"keep_change\"}` objects."
                    .to_string(),
            ));
        }
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(Invocation::failed(
                "one `test_changes` item is not an object",
                "**nothing was handed in.** Each item is \
                 `{\"test\": \"path#name\", \"verdict\": \"keep_change\" | \"restore\", \"why\": \"...\"}`."
                    .to_string(),
            ));
        };
        let Some(test) = obj
            .get("test")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(Invocation::failed(
                "one `test_changes` item names no `test`",
                "**nothing was handed in.** `test` is the flagged test, keyed `path#name` exactly \
                 as the brief showed it."
                    .to_string(),
            ));
        };
        let Some(word) = obj.get("verdict").and_then(Value::as_str) else {
            return Err(Invocation::failed(
                format!("the answer for `{test}` names no `verdict`"),
                "**nothing was handed in.** Each answer's `verdict` is `keep_change` or `restore`."
                    .to_string(),
            ));
        };
        // The closed set, refused by name and never defaulted: a word outside it must not read as
        // `keep_change`, which is the word that lets a removed test land.
        let Some(answer) = TestAnswer::parse(word) else {
            return Err(Invocation::failed(
                format!("`{word}` is not an answer about `{test}`"),
                format!(
                    "**nothing was handed in.** A test's verdict is one of: {} — the words are \
                     exact.",
                    TestAnswer::ALL
                        .iter()
                        .map(|a| a.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        };
        out.push(TestVerdict {
            test: test.to_string(),
            answer,
            why: obj
                .get("why")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string(),
        });
    }
    Ok(out)
}

impl Tool for ReviewVerdictTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            TOOL,
            "Hand your verdict in: the decision you reached on the branch you were asked to \
             review, with your reasons and what you looked at. This call IS your answer — the \
             queue takes the entry off its board because the verdict reached it, and a reply in \
             prose without this call has judged nothing. Call it once, when you have judged; \
             after it you may keep talking, and the session that started you reads that in your \
             own transcript.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "verdict": {
                        "type": "string",
                        "enum": ["accept", "reject", "needs_human"],
                        "description": "accept: the change does what the brief asked without breaking what was there — and in a review of a RED tip, whose brief IS the red, it means the code is sound and the red is not in it. reject: it does not, and the reasons say why. needs_human: you cannot decide from what you can see, and a person must."
                    },
                    "reasons": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Why, one reason per item, in your own words. A rejection without reasons is a refusal nobody can act on."
                    },
                    "files": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "The files you actually read, as paths. An empty list is recorded as nothing looked at."
                    },
                    "commands": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "The commands you actually ran, one simple command per item, written the way you ran it."
                    },
                    "test_changes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "test": {"type": "string", "description": "The flagged test, keyed `path#name` exactly as the brief showed it."},
                                "verdict": {"type": "string", "enum": ["keep_change", "restore"], "description": "keep_change: the behaviour change is intended and the ask justifies it. restore: a person-facing or operator-requested behaviour was removed and should not have been, and it stops the landing."},
                                "why": {"type": "string", "description": "Your reason for this one, in your own words."}
                            },
                            "required": ["test", "verdict"]
                        },
                        "description": "Your answer about EACH test the brief listed as deleted, renamed or rewritten. Leave it out only when the brief listed none."
                    }
                },
                "required": ["verdict"]
            }),
            // Session state, and not a write: the review queue's own row, and nothing the operator
            // owns. A verdict nobody can answer unattended is a review that can never finish.
            Access::Session,
        )
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        // An unknown top-level field is refused by name, as `todo_write` does: a field silently
        // ignored is how a wrong call becomes a quiet one, here a verdict with no evidence.
        if let Some(obj) = args.as_object() {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "verdict" | "reasons" | "files" | "commands" | "test_changes"
                ) {
                    return Invocation::failed(
                        format!("`{key}` is not an argument of `{TOOL}`"),
                        format!(
                            "**nothing was handed in.** The arguments are `verdict` (one of \
                             {}), `reasons`, `files`, `commands` and `test_changes`.",
                            Decision::ALL
                                .iter()
                                .map(|d| d.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    );
                }
            }
        }
        let Some(word) = args.get("verdict").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "this call names no verdict",
                format!(
                    "**nothing was handed in.** `verdict` is the one required argument, and it \
                     is one of: {}.",
                    Decision::ALL
                        .iter()
                        .map(|d| d.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        };
        // The closed set, checked here and refused by name, so the door and the row cannot disagree
        // about `accept`. Never defaulted: guessing a word lands or parks work nobody decided.
        let Some(decision) = Decision::parse(word.trim()) else {
            return Invocation::failed(
                format!("`{word}` is not a verdict"),
                format!(
                    "**nothing was handed in.** A verdict is one of: {} — the words are exact.",
                    Decision::ALL
                        .iter()
                        .map(|d| d.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        };
        let reasons = match list(args, "reasons") {
            Ok(v) => v,
            Err(refusal) => return refusal,
        };
        let files = match list(args, "files") {
            Ok(v) => v,
            Err(refusal) => return refusal,
        };
        let commands = match list(args, "commands") {
            Ok(v) => v,
            Err(refusal) => return refusal,
        };
        let test_verdicts = match test_verdicts(args) {
            Ok(v) => v,
            Err(refusal) => return refusal,
        };
        let said = Submission {
            decision,
            reasons,
            looked_at: LookedAt { files, commands },
            test_verdicts,
        };
        match self.desk.submit(&self.who, said) {
            Ok(verdict) => Invocation::ok(format!(
                "{}\nHanded in. The queue's own pass writes this onto the entry's review row, and \
                 the row comes off the review queue's board when it does — nothing else is needed \
                 from you. Finish your reply with what you found; the session that started you \
                 reads it there.",
                verdict.render()
            )),
            Err(why) => Invocation::failed(
                why,
                format!(
                    "**nothing was handed in**, and no entry's row was touched. `{TOOL}` is the \
                     reviewer's own door: it is open to a gatekeeper child that the review \
                     queue's session started for an entry waiting for a verdict, and to nobody \
                     else."
                ),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::HostBackend;
    use crate::backend::tempdir::TempDir;
    use crate::events::RecordingToolSink;
    use crate::runtime::{Registry, ToolRuntime};
    use letibot_transcript::{ToolCall, ToolOutcome};

    fn request() -> ReviewRequest {
        ReviewRequest {
            brief: "make the reader keep the last record".into(),
            branch: "agent/reader".into(),
            base_sha: "abc123".into(),
            cut_from: String::new(),
            head_sha: String::new(),
            cwd: String::new(),
            test_changes: crate::gatekeeper::TestChanges::default(),
        }
    }

    /// A desk with one review open on `sub-1`, and the tool seated in the session `who`.
    fn desk_with_a_review(who: &str) -> (Arc<ReviewDesk>, ToolRuntime) {
        desk_with(who, request())
    }

    /// The same, opened with a request the test wrote - the case being what the reviewer was ASKED
    /// about, which for a changed test is the list it must answer (R557).
    fn desk_with(who: &str, req: ReviewRequest) -> (Arc<ReviewDesk>, ToolRuntime) {
        let desk = Arc::new(ReviewDesk::new());
        desk.opened("s-host", "sub-1", "m-1", req);
        let mut reg = Registry::new();
        reg.register(Box::new(ReviewVerdictTool::new(desk.clone(), who)))
            .expect("the tool registers");
        let dir = TempDir::new();
        let backend = HostBackend::new(dir.path()).expect("a backend");
        // The temp dir outlives the backend only within one test; leak it there rather than
        // complicate every caller - `todo`'s own tests do the same.
        std::mem::forget(dir);
        (desk, ToolRuntime::new(reg, Box::new(backend)))
    }

    /// A review whose change DELETES one test: the list the detector hands the reviewer, and the id
    /// its answer must be keyed on.
    fn a_flagged_request() -> ReviewRequest {
        ReviewRequest {
            test_changes: crate::gatekeeper::TestChanges {
                changes: vec![crate::testchange::TestChange {
                    kind: crate::testchange::TestChangeKind::Deleted,
                    path: "src/lib.rs".into(),
                    name: "keeps_the_last_record".into(),
                    old: "#[test]\nfn keeps_the_last_record() {}\n".into(),
                    new: String::new(),
                    moved_to: String::new(),
                }],
                unreadable: Vec::new(),
            },
            ..request()
        }
    }

    fn call(args: &str) -> ToolCall {
        ToolCall {
            id: "c0".into(),
            name: TOOL.into(),
            arguments: args.into(),
        }
    }

    /// A refusal read as a whole: the sentence the tool named as the reason, then the body it
    /// handed back. A refusal is two halves by construction - `Invocation::failed(what, advice)`  -
    /// and a test that read only one of them would miss half of what the model is told.
    fn refusal(r: &crate::result::ToolResult) -> String {
        match &r.outcome {
            ToolOutcome::Failed { reason } => format!("{reason}\n{}", r.payload),
            other => panic!("not a refusal: {other:?}"),
        }
    }

    /// The child's verdict is the child's act, and it is recorded as one. The call is made
    /// by the session the review was opened for, and what comes back is the verdict it just
    /// handed in - the same rendering a person reads - so the reviewer can see the queue has it.
    #[test]
    fn a_reviewers_own_call_hands_its_verdict_in() {
        let (desk, rt) = desk_with_a_review("sub-1");
        let mut sink = RecordingToolSink::new();
        let r = rt.invoke(
            "t1",
            &call(
                r#"{"verdict": "reject",
                    "reasons": ["the brief asked for X and the change does Y"],
                    "files": ["src/reader.rs"],
                    "commands": ["git diff abc123...agent/reader"]}"#,
            ),
            &mut sink,
        );
        assert!(
            matches!(r.outcome, ToolOutcome::Ok),
            "the reviewer's own verdict is accepted: {r:?}"
        );
        assert!(r.payload.contains("agent/reader"), "{}", r.payload);
        assert!(r.payload.contains("reject"), "{}", r.payload);
        assert!(
            r.payload.contains("Handed in"),
            "the reply says what happens next: {}",
            r.payload
        );

        // And it is on the desk, waiting for the daemon's own write - not written by the
        // tool, and not written by the child either: the queue's pass takes it.
        let taken = desk
            .take_verdict("sub-1")
            .expect("the submission is waiting for the pass");
        assert_eq!(taken.decision, Decision::Reject);
        assert_eq!(
            taken.reasons,
            vec!["the brief asked for X and the change does Y"]
        );
        assert_eq!(taken.looked_at.files, vec!["src/reader.rs"]);
        assert_eq!(
            taken.looked_at.commands,
            vec!["git diff abc123...agent/reader"]
        );
        assert!(
            desk.take_verdict("sub-1").is_none(),
            "and it is taken ONCE, so no pass can write it twice"
        );
    }

    /// The reviewer's answer on a changed test is handed in with the verdict (R557): the word it said,
    /// the test it said it about, and its reason - the queue decides what that means, here.
    #[test]
    fn a_reviewer_answers_for_a_changed_test() {
        let (desk, rt) = desk_with("sub-1", a_flagged_request());
        let mut sink = RecordingToolSink::new();
        let r = rt.invoke(
            "t1",
            &call(
                r#"{"verdict": "accept",
                    "reasons": ["the ask says the behaviour goes"],
                    "files": ["src/lib.rs"],
                    "commands": ["git diff abc123...agent/reader"],
                    "test_changes": [{"test": "src/lib.rs#keeps_the_last_record",
                                      "verdict": "restore",
                                      "why": "the guarantee is operator-facing"}]}"#,
            ),
            &mut sink,
        );
        assert!(
            matches!(r.outcome, ToolOutcome::Ok),
            "the answer is taken: {r:?}"
        );
        let taken = desk
            .take_verdict("sub-1")
            .expect("the submission is waiting for the pass");
        assert_eq!(taken.test_verdicts.len(), 1, "{taken:?}");
        assert_eq!(
            taken.test_verdicts[0].test,
            "src/lib.rs#keeps_the_last_record"
        );
        assert_eq!(taken.test_verdicts[0].answer, TestAnswer::Restore);
        assert_eq!(
            taken.test_verdicts[0].why,
            "the guarantee is operator-facing"
        );
    }

    /// An answer about a test NOBODY flagged is refused by name, with the id that was actually asked
    /// about: a key that does not match a flag would be an answer to no question, and a `restore` on
    /// a name the reviewer invented could stop a landing for nothing.
    #[test]
    fn an_answer_about_a_test_nobody_flagged_is_refused() {
        let (_desk, rt) = desk_with("sub-1", a_flagged_request());
        let mut sink = RecordingToolSink::new();
        let r = rt.invoke(
            "t1",
            &call(
                r#"{"verdict": "accept", "reasons": ["done"], "files": [], "commands": [],
                    "test_changes": [{"test": "src/lib.rs#a_test_that_was_not_flagged",
                                      "verdict": "keep_change"}]}"#,
            ),
            &mut sink,
        );
        let said = refusal(&r);
        assert!(
            said.contains("a_test_that_was_not_flagged"),
            "it names the stray key: {said}"
        );
        assert!(
            said.contains("src/lib.rs#keeps_the_last_record"),
            "and the id that was asked for: {said}"
        );
    }

    /// A word outside the two answers is refused rather than read as the nearer one - `keep_change`
    /// is the answer that lets a test's removal through.
    #[test]
    fn an_answer_word_outside_the_set_is_refused() {
        let (_desk, rt) = desk_with("sub-1", a_flagged_request());
        let mut sink = RecordingToolSink::new();
        let r = rt.invoke(
            "t1",
            &call(
                r#"{"verdict": "accept", "reasons": ["done"], "files": [], "commands": [],
                    "test_changes": [{"test": "src/lib.rs#keeps_the_last_record",
                                      "verdict": "probably_fine"}]}"#,
            ),
            &mut sink,
        );
        let said = refusal(&r);
        assert!(said.contains("probably_fine"), "{said}");
        for word in TestAnswer::ALL.iter().map(|a| a.as_str()) {
            assert!(said.contains(word), "the sentence names `{word}`: {said}");
        }
    }

    /// A verdict that is waiting can be SEEN without being taken - the queue's worker asks
    /// this before it calls a finished reviewer gone, and the pass that writes the row must still
    /// find its submission where it was.
    #[test]
    fn a_verdict_waiting_can_be_peeked_without_being_taken() {
        let (desk, rt) = desk_with_a_review("sub-1");
        assert!(
            !desk.verdict_waiting("sub-1"),
            "nothing has been handed in yet"
        );
        assert!(!desk.verdict_waiting("sub-2"), "and not by a stranger");
        let mut sink = RecordingToolSink::new();
        let r = rt.invoke("t1", &call(r#"{"verdict": "accept"}"#), &mut sink);
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{r:?}");

        assert!(desk.verdict_waiting("sub-1"), "the verdict is waiting");
        assert!(
            desk.verdict_waiting("sub-1"),
            "and asking again does not spend it"
        );
        assert!(!desk.verdict_waiting("sub-2"), "still nobody else's");
        let taken = desk
            .take_verdict("sub-1")
            .expect("the pass that writes the row still finds it");
        assert_eq!(taken.decision, Decision::Accept);
        assert!(
            !desk.verdict_waiting("sub-1"),
            "and once taken there is nothing waiting"
        );
    }

    /// A child of some OTHER session cannot submit for this queue: the desk is the only thing that
    /// knows which children the queue asked, so an unasked session is refused by name and nothing
    /// is recorded.
    #[test]
    fn a_session_that_was_never_asked_cannot_submit() {
        for who in ["s-other-child", "s-host", "sub-2"] {
            let (desk, rt) = desk_with_a_review(who);
            let mut sink = RecordingToolSink::new();
            let r = rt.invoke(
                "t1",
                &call(r#"{"verdict": "accept", "reasons": ["looks fine"]}"#),
                &mut sink,
            );
            let ToolOutcome::Failed { .. } = r.outcome else {
                panic!("`{who}` is not reviewing anything and must be refused: {r:?}");
            };
            let said = refusal(&r);
            assert!(
                said.contains("is not reviewing an entry of the merge queue"),
                "the refusal says what is wrong: {said}"
            );
            assert!(
                said.contains("No verdict was recorded"),
                "and that nothing happened: {said}"
            );
            assert!(
                desk.take_verdict("sub-1").is_none(),
                "the review is untouched: a verdict from `{who}` was recorded anyway"
            );
        }
    }

    /// A review is judged once. A second call from the same reviewer is refused, naming the branch
    /// and the entry, so a retry or a change of mind cannot hand the queue a second judgement.
    #[test]
    fn a_second_verdict_from_one_reviewer_is_refused() {
        let (desk, rt) = desk_with_a_review("sub-1");
        let mut sink = RecordingToolSink::new();
        let first = rt.invoke(
            "t1",
            &call(r#"{"verdict": "accept", "reasons": ["the test covers it"]}"#),
            &mut sink,
        );
        assert!(matches!(first.outcome, ToolOutcome::Ok), "{first:?}");
        let second = rt.invoke(
            "t2",
            &call(r#"{"verdict": "reject", "reasons": ["on reflection"]}"#),
            &mut sink,
        );
        let ToolOutcome::Failed { .. } = second.outcome else {
            panic!("one review is judged once: {second:?}");
        };
        let said = refusal(&second);
        assert!(
            said.contains("has already handed a verdict in")
                && said.contains("agent/reader")
                && said.contains("m-1"),
            "the refusal names the review it is about: {said}"
        );
        assert_eq!(
            desk.take_verdict("sub-1").map(|s| s.decision),
            Some(Decision::Accept),
            "and the FIRST verdict is the one the daemon writes"
        );
    }

    /// A word outside the closed set is refused and never defaulted, and so is an unknown field:
    /// guessing `accept` lands a branch nobody accepted, and an ignored field records no evidence.
    #[test]
    fn a_verdict_outside_the_closed_set_or_with_a_stray_field_is_refused() {
        let (desk, rt) = desk_with_a_review("sub-1");
        let mut sink = RecordingToolSink::new();
        for (args, want) in [
            (
                r#"{"verdict": "probably", "reasons": ["hmm"]}"#,
                "is not a verdict",
            ),
            (r#"{}"#, "names no verdict"),
            (
                r#"{"verdict": "accept", "reason": "looks fine"}"#,
                "is not an argument",
            ),
            (
                r#"{"verdict": "accept", "files": "src/x.rs", "reasons": 7}"#,
                "one item is not a string",
            ),
        ] {
            let r = rt.invoke("t1", &call(args), &mut sink);
            let ToolOutcome::Failed { .. } = r.outcome else {
                panic!("`{args}` must be refused: {r:?}");
            };
            let said = refusal(&r);
            assert!(
                said.contains(want),
                "want {want:?} in the refusal for `{args}`: {said}"
            );
            assert!(
                said.contains("nothing was handed in"),
                "and the refusal says nothing happened: {said}"
            );
        }
        assert!(desk.is_empty() || desk.take_verdict("sub-1").is_none());
        assert_eq!(desk.len(), 1, "no refused call closed or added a review");
    }

    /// A single string where a list belongs is read as one item, and `none` is recorded as
    /// nothing looked at rather than as a file called `none` - the rule the old closing block
    /// kept, kept here because the words mean the same thing to a reviewer.
    #[test]
    fn a_lone_string_is_one_item_and_none_is_nothing() {
        let (desk, rt) = desk_with_a_review("sub-1");
        let mut sink = RecordingToolSink::new();
        let r = rt.invoke(
            "t1",
            &call(
                r#"{"verdict": "needs_human", "reasons": "the spec is ambiguous about the retry",
                    "files": "none", "commands": []}"#,
            ),
            &mut sink,
        );
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{r:?}");
        let taken = desk.take_verdict("sub-1").expect("handed in");
        assert_eq!(taken.decision, Decision::NeedsHuman);
        assert_eq!(taken.reasons, vec!["the spec is ambiguous about the retry"]);
        assert!(taken.looked_at.files.is_empty(), "`none` is not a file");
        assert!(taken.looked_at.commands.is_empty());
    }

    /// The tool is session state and never a card. A verdict that needed a person to approve
    /// it would be a review that can never finish unattended, and the child that hands one in is
    /// a child with no head of its own.
    #[test]
    fn the_verdict_is_session_state_and_raises_no_card() {
        let tool = ReviewVerdictTool::new(Arc::new(ReviewDesk::new()), "sub-1");
        let access = tool.schema().access;
        assert_eq!(access, Access::Session);
        assert!(access.is_unattended(), "nobody is asked about a verdict");
    }

    /// The desk is the one thing both sides hold, so the daemon's half is measured on the object
    /// the child's half writes to: open a review, hand one in, take it. And a pass closes only its
    /// own reviews, since the daemon runs that pass for every session it holds.
    #[test]
    fn the_desk_is_what_both_halves_share_and_only_the_opener_closes() {
        let desk = ReviewDesk::new();
        assert!(desk.is_empty());
        desk.opened("s-gatekeeper", "sub-1", "m-1", request());
        desk.opened("s-gatekeeper", "sub-2", "m-2", request());
        desk.opened("s-other", "sub-3", "m-3", request());
        assert_eq!(desk.len(), 3);
        assert!(desk.is_open_for("m-1") && desk.is_open_for("m-2"));
        assert!(!desk.is_open_for("m-4"));

        // The pass sees its own and nobody else's.
        let open = desk.open("s-gatekeeper");
        assert_eq!(open.len(), 2, "oldest first, and only this host's");
        assert_eq!(open[0].child, "sub-1");
        assert_eq!(open[0].entry_id, "m-1");
        assert_eq!(open[0].req.branch, "agent/reader");
        assert_eq!(desk.open("s-nobody").len(), 0);

        // And a pass that hosts nothing closes nothing. The daemon's own session is this
        // shape exactly, so an unscoped `keep` here would close every host's reviews.
        desk.keep("s-other", &[]);
        assert_eq!(
            desk.len(),
            2,
            "`s-other` closed the one it opened and left the queue's alone"
        );
        assert!(
            !desk.is_open_for("m-3"),
            "the review `s-other` opened is the one it closed"
        );
        assert!(
            desk.is_open_for("m-1") && desk.is_open_for("m-2"),
            "and the two it never opened are untouched"
        );

        // The host keeps one and closes the other: the closed one takes no verdict any more.
        desk.keep("s-gatekeeper", &["sub-2".to_string()]);
        assert_eq!(desk.len(), 1);
        let refused = desk
            .submit(
                "sub-1",
                Submission {
                    decision: Decision::Accept,
                    reasons: Vec::new(),
                    looked_at: LookedAt::default(),
                    test_verdicts: Vec::new(),
                },
            )
            .unwrap_err();
        assert!(refused.contains("is not reviewing an entry"), "{refused}");
        assert!(
            desk.submit(
                "sub-2",
                Submission {
                    decision: Decision::Accept,
                    reasons: Vec::new(),
                    looked_at: LookedAt::default(),
                    test_verdicts: Vec::new(),
                }
            )
            .is_ok(),
            "the review that is still open still takes a verdict"
        );
    }
}
