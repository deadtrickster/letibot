//! The gatekeeper: the reviewer that judges a subagent's work before it can land.
//! It is given the child's brief and never its report, and it answers with a
//! `review_verdict` call rather than with prose somebody reads a label out of.

use crate::testchange::{self, TestChange};

/// The tests a change deletes, renames or rewrites, and the files the detector could not read.
/// Empty is the common case and costs nothing: no block in the brief, no question in the verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestChanges {
    pub changes: Vec<TestChange>,
    /// Paths the detector could not read. The list is then INCOMPLETE, and the reviewer is told so
    /// rather than shown an empty list that reads as *nothing changed*.
    pub unreadable: Vec<String>,
}

impl TestChanges {
    pub fn empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// What one run of the detector said.
    pub fn from_found(found: testchange::Found) -> Self {
        TestChanges {
            changes: found.changes,
            unreadable: found.unreadable,
        }
    }
}

impl From<testchange::Found> for TestChanges {
    fn from(found: testchange::Found) -> Self {
        Self::from_found(found)
    }
}

/// The reviewer's answer about ONE flagged test. The queue's own `Decision` is about the branch;
/// this is about a test, and a `Restore` stops a landing an `Accept` would otherwise carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestAnswer {
    /// The behaviour change is intended, and the ask justifies it.
    KeepChange,
    /// A person-facing or operator-requested behaviour was removed and should not have been.
    Restore,
}

impl TestAnswer {
    pub const ALL: [TestAnswer; 2] = [TestAnswer::KeepChange, TestAnswer::Restore];

    pub fn as_str(self) -> &'static str {
        match self {
            TestAnswer::KeepChange => "keep_change",
            TestAnswer::Restore => "restore",
        }
    }

    /// The word names an answer, or nothing: an unknown word is never read as `keep_change`,
    /// because a typo must not land the removal of a test a person asked for.
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == word.trim())
    }
}

/// One answer, keyed on the `path#name` the brief showed. There is no field for the branch or the
/// base: those are the [`ReviewRequest`]'s, as always.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestVerdict {
    pub test: String,
    pub answer: TestAnswer,
    /// The reviewer's reason, which may be empty.
    pub why: String,
}

/// The request the gatekeeper is given: the original brief, verbatim, and the
/// placement facts. There is no field for a report, so a report cannot be smuggled
/// in, and the prompt is a function of exactly these fields and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    /// The prompt the child was spawned with, verbatim. The only framing the
    /// reviewer is allowed to start from.
    pub brief: String,
    /// The branch the work landed on. Named in the verdict, because a verdict
    /// against a branch nobody can name is not evidence.
    pub branch: String,
    /// The base the diff RUNS FROM: `merge-base <branch> <target>` at the moment this reviewer was
    /// started, which is what `base...head` and `base..head` both mean. Not the sha the branch was
    /// cut from - that is [`ReviewRequest::cut_from`], and the two part company as soon as the
    /// target takes commits of its own under the branch.
    pub base_sha: String,
    /// The base the ROW records, written once when the branch was enqueued. The prompt names it
    /// only when it disagrees with `base_sha`, so a reviewer is never left wondering which of two
    /// shas it was given. Empty when there is no row behind the request.
    pub cut_from: String,
    /// The head under review: the diff read is `base...head_sha`, not `base...branch`, so a
    /// commit made while the review runs is not part of what was judged. Empty means the
    /// branch as it is.
    pub head_sha: String,
    /// Where to run the review's commands: the repository on the host, or empty for the
    /// reviewer's own workspace (a VM booted on a clone of the branch).
    pub cwd: String,
    /// The tests this change deletes, renames or rewrites, found by [`testchange::detect`] when the
    /// reviewer was started. Empty means the change adds tests or touches none: no extra question,
    /// no extra cost.
    pub test_changes: TestChanges,
}

impl ReviewRequest {
    /// The sha a DIFF is read from: the merge base when git could name one, and otherwise the point
    /// the row records - a red target's base is its head's parent by design, and a row whose
    /// `merge-base` git could not answer still has one. This is what a command is built from;
    /// [`ReviewRequest::base_sha`] is what the prompt's LABEL rests on, an empty one there meaning
    /// "not a merge base" (R537).
    pub fn diff_from(&self) -> &str {
        let base = self.base_sha.trim();
        if base.is_empty() {
            self.cut_from.trim()
        } else {
            base
        }
    }

    /// The brief's section about the tests this change deletes, renames or rewrites, and the
    /// question the reviewer must answer about each. Empty when there is nothing to say, so a
    /// change that only adds tests is briefed exactly as it was before this existed.
    pub fn test_change_block(&self, head: &str) -> String {
        let tc = &self.test_changes;
        let from = self.diff_from();
        if tc.changes.is_empty() {
            // Nothing flagged AND A BROKEN READ is not the same as nothing flagged: an empty list
            // read from a diff git would not show is the mistake this whole rule exists to stop.
            return if tc.unreadable.is_empty() {
                String::new()
            } else {
                format!(
                    "The changed-test detector could not read {} file(s) of this diff: {}. The list \
                     it would have given is INCOMPLETE, so read `git diff {from}...{head}` yourself \
                     for a test deleted or rewritten, and judge any you find as the rule below \
                     says.\n\n",
                    tc.unreadable.len(),
                    tc.unreadable.join(", ")
                )
            };
        }
        let mut out = String::from(
            "Tests this change DELETES, RENAMES or REWRITES. Each existed at the base; a test that \
             changes is a behaviour change, and a green suite cannot tell one that was meant from \
             one that quietly dropped a promise. Answer EVERY one:\n\n",
        );
        for (i, c) in tc.changes.iter().enumerate() {
            let moved = match c.kind {
                testchange::TestChangeKind::Renamed => format!(" -> {}", c.moved_to),
                _ => String::new(),
            };
            out.push_str(&format!(
                "[{}] {}  {}{}\n",
                i + 1,
                c.kind.as_str(),
                // The id, not the path: this is the exact string the answer is keyed on, and a shell
                // case's name appears nowhere in the text that follows.
                c.id(),
                moved
            ));
            for (label, text) in [("was", c.old.as_str()), ("now", c.new.as_str())] {
                if text.is_empty() {
                    continue;
                }
                out.push_str(&format!("  --- {label}\n"));
                for line in text.split('\n') {
                    out.push_str(&format!("    {line}\n"));
                }
            }
        }
        out.push_str(
            "\nYour verdict must carry `test_changes`: one item per test above, keyed on the \
             `path#name` exactly as shown, each with `verdict` one of `keep_change` - the behaviour \
             change is intended and the ask justifies it - or `restore`, which says a person-facing \
             or operator-requested behaviour was removed and should not have been. A `restore` \
             stops the landing whatever the rest of your verdict says, and a flagged test left \
             unanswered is not a verdict the queue accepts: it has judged the change without the \
             one thing it was asked about.\n\n",
        );
        out
    }
}

/// The decision the gatekeeper reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The artifact does what the brief asked, without breaking what was there.
    Accept,
    /// It does not, and the reasons say why.
    Reject,
    /// The reviewer cannot decide from what it can see; a person must.
    NeedsHuman,
}

impl Decision {
    pub fn as_str(&self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::Reject => "reject",
            Decision::NeedsHuman => "needs_human",
        }
    }

    /// Every decision, in the order the queue reads them. An `Accept` is the only one that
    /// lands and the other two are parked for a person, which is why `Accept` is first and
    /// the two refusals follow in the order a reviewer is likelier to mean them.
    pub const ALL: [Decision; 3] = [Decision::Accept, Decision::Reject, Decision::NeedsHuman];

    /// The decision a stored word names, if it names one. `None` for a word outside the set,
    /// and that is a refusal rather than a default: reading an unknown word as `Accept` would
    /// land a branch on the strength of a typo.
    pub fn parse(stored: &str) -> Option<Decision> {
        Self::ALL.into_iter().find(|d| d.as_str() == stored)
    }
}

/// What the reviewer actually looked at: the files it read and the commands it ran. A
/// verdict that names no files and runs no commands is an opinion, and this is the field
/// that keeps the two apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LookedAt {
    /// The files the reviewer read.
    pub files: Vec<String>,
    /// The commands the reviewer ran: `git diff`, `git log`, and the like.
    pub commands: Vec<String>,
}

/// The verdict: the entry judged, the decision, the reasons, and the evidence. The branch
/// and base come from the [`ReviewRequest`] the reviewer was asked about, so a verdict can
/// never name a SHA the queue did not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The branch judged.
    pub branch: String,
    /// The base SHA judged.
    pub base_sha: String,
    /// The decision.
    pub decision: Decision,
    /// The reasons, in the reviewer's words.
    pub reasons: Vec<String>,
    /// What the reviewer actually looked at.
    pub looked_at: LookedAt,
}

impl Verdict {
    /// A verdict against the request it was asked about, so it can never name a SHA the
    /// queue did not.
    pub fn for_request(
        req: &ReviewRequest,
        decision: Decision,
        reasons: Vec<String>,
        looked_at: LookedAt,
    ) -> Self {
        Verdict {
            branch: req.branch.clone(),
            // The base the reviewer was TOLD to diff from, not the row's field it was not given: a
            // verdict rendered under a blank `base` names no tree it judged (R537).
            base_sha: req.diff_from().to_string(),
            decision,
            reasons,
            looked_at,
        }
    }

    /// The operator-visible rendering, in the house voice.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "gatekeeper verdict\n  branch   {}\n  base     {}\n  decision {}\n",
            self.branch,
            self.base_sha,
            self.decision.as_str()
        ));
        out.push_str("  reasons\n");
        if self.reasons.is_empty() {
            out.push_str("    (none)\n");
        } else {
            for r in &self.reasons {
                out.push_str(&format!("    - {r}\n"));
            }
        }
        out.push_str("  looked at\n");
        if self.looked_at.files.is_empty() && self.looked_at.commands.is_empty() {
            out.push_str("    (nothing named)\n");
        } else {
            if !self.looked_at.files.is_empty() {
                out.push_str(&format!(
                    "    files    {}\n",
                    self.looked_at.files.join(", ")
                ));
            }
            if !self.looked_at.commands.is_empty() {
                out.push_str(&format!(
                    "    commands {}\n",
                    self.looked_at.commands.join("; ")
                ));
            }
        }
        out
    }
}

/// What a reviewer hands in: the verdict as the child's own act, not prose somebody else read.
/// There is no field for the branch or the base; those are the [`ReviewRequest`]'s, joined to
/// this at the daemon's write, so a verdict can never name a SHA the queue did not hand over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    /// One word out of [`Decision::ALL`], and nothing else: a word outside the set is refused
    /// by the door rather than defaulted, because guessing `Accept` lands a branch nobody
    /// accepted and guessing `Reject` parks work nobody rejected.
    pub decision: Decision,
    /// Why, in the reviewer's own words.
    pub reasons: Vec<String>,
    /// What it actually looked at.
    pub looked_at: LookedAt,
    /// Its answer about each flagged test - empty when the change flagged none, and read as
    /// UNANSWERED when it did. A branch that rewrites a test cannot be accepted as a whole while
    /// the rewrite goes unjudged (R557).
    pub test_verdicts: Vec<TestVerdict>,
}

/// What the flagged tests say about a verdict that has come in. Both arms stop a landing, for two
/// different reasons, and the queue tells the author and the operator each one in its own words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestGate {
    /// Answered `restore`: behaviour a person asked for was removed.
    pub restore: Vec<TestChange>,
    /// Flagged, and the reviewer answered nothing about it.
    pub unanswered: Vec<TestChange>,
}

impl TestGate {
    pub fn blocks(&self) -> bool {
        !self.restore.is_empty() || !self.unanswered.is_empty()
    }
}

/// The tests named for a refusal a person can act on without opening the row: each with what was
/// done to it and where it lives.
pub fn test_change_names(list: &[TestChange]) -> String {
    list.iter()
        .map(|c| format!("{} ({} there)", c.id(), c.kind.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The flagged tests against the answers that came back. `None` when the change flagged nothing,
/// which is every change that only adds tests: no question was asked, so none can be missing.
/// An answer keyed on a test that was never flagged is refused at the door
/// ([`crate::builtins::verdict::ReviewDesk::submit`]), so only real names are matched here.
pub fn test_gate(req: &ReviewRequest, said: &Submission) -> Option<TestGate> {
    if req.test_changes.changes.is_empty() {
        return None;
    }
    let mut gate = TestGate::default();
    for c in &req.test_changes.changes {
        match said.test_verdicts.iter().find(|v| v.test == c.id()) {
            Some(v) if v.answer == TestAnswer::Restore => gate.restore.push(c.clone()),
            // No answer at all is not `keep_change`: the reviewer never said the removal was
            // meant. That is a question for a person, not a pass.
            None => gate.unanswered.push(c.clone()),
            Some(_) => {}
        }
    }
    Some(gate)
}

/// Which door a review's verdict goes through: the `review_verdict` tool a letibot reviewer holds,
/// or the structured output of a headless Claude Code run (`claude -p --json-schema`). The verdict
/// behind either is the same one - [`Decision`], the reasons, what it looked at - and that is what
/// makes a Claude reviewer and a letibot reviewer interchangeable in a panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Door {
    /// A session reviewer: it hands its verdict in by calling the tool.
    Tool,
    /// A process reviewer: its answer is the run's `structured_output`, so no tool exists to call.
    StructuredOutput,
}

impl Door {
    /// Rule 4 in this door's words: the one act that hands a verdict in, and what a review that
    /// never makes it means. The two are the same demand, and a prompt that named the wrong door
    /// would send a reviewer looking for a tool it does not hold.
    fn fourth(self) -> &'static str {
        match self {
            Door::Tool => {
                "4. **Hand the verdict in with `review_verdict`.** Your verdict is not prose and \
                 it is not a block at the end of your reply: call `review_verdict` ONCE, when you \
                 have judged, with `verdict` one of `accept`, `reject` or `needs_human`, and with \
                 `reasons`, `files` and `commands` — the reasons in your own words, and the files \
                 you read and the commands you ran against the branch and base above, because a \
                 verdict against a SHA nobody can name is not evidence. **That call is the whole \
                 of your answer to the queue**: the row comes off its board because the verdict \
                 reached it, and a reply that ends in prose without that call has judged nothing — \
                 the entry waits and this attempt is counted against it. Explain what you found \
                 in your reply too — the session that started you reads it there — and keep to \
                 the evidence."
            }
            Door::StructuredOutput => {
                "4. **Hand the verdict in as this run's structured output.** Your verdict is not \
                 prose and it is not a block at the end of your reply: answer with the object the \
                 schema you were given describes — `decision` one of `accept`, `reject` or \
                 `needs_human`, and `reasons`, `files` and `commands`, the reasons in your own \
                 words and the files you read and the commands you ran against the branch and base \
                 above, because a verdict against a SHA nobody can name is not evidence. **That \
                 object is the whole of your answer to the queue**: the row comes off its board \
                 because the verdict reached it, and a run that ends in prose without it has \
                 judged nothing — the entry waits and this attempt is counted against it. Say in \
                 `reasons` what you found, since there is no other field for it, and keep to the \
                 evidence."
            }
        }
    }

    /// Rule 5's opening, before the example commands: one simple command per call, and what a
    /// compound one costs in THIS run - a permission card for a session reviewer, a refusal for a
    /// headless one, which has nobody to grant it.
    fn fifth(self) -> &'static str {
        match self {
            Door::Tool => {
                "5. **One command per call.** Every `bash` call runs exactly one simple \
                 command: no `&&`, no `;`, no `|`, no `>` or `<` to a file, no `$(…)` or \
                 backticks, and no `cd`-then-command. The permission rules are tested one \
                 simple command at a time — a substitution, a redirection to a file and a group \
                 are never matched — so a compound command is a card for a person, and a review \
                 that uses them cannot run unattended: with nobody at the keyboard the call is \
                 not run at all, the attempt fails, and the queue spends one of the three attempts \
                 it has."
            }
            Door::StructuredOutput => {
                "5. **One command per call.** Every `Bash` call runs exactly one simple \
                 command: no `&&`, no `;`, no `|`, no `>` or `<` to a file, no `$(…)` or \
                 backticks, and no `cd`-then-command. The tools this run was started with are \
                 preapproved one whole command at a time, and there is nobody to ask about one \
                 that is not: a compound command is refused, so the review cannot run unattended \
                 with one, the attempt fails, and the queue spends one of the three attempts it \
                 has."
            }
        }
    }

    /// What follows the example commands: the two substitutions a reviewer reaches for a compound
    /// command to get, and the `commands` field named as a list - which is the one `;` a reader
    /// might otherwise expect.
    fn after_the_shapes(self) -> &'static str {
        let (dir, narrow, field) = match self {
            Door::Tool => (
                "When you need another directory, pass it to the tool — `bash` takes a `cwd`, and \
                 `read`, `grep` and `glob` take a path — rather than `cd`-ing to it first.",
                "When you want a shorter output, ask for a narrower command (`git diff --stat`, \
                 `git log --oneline -5`) rather than piping it into `head`.",
                "`review_verdict`",
            ),
            Door::StructuredOutput => (
                "When you need another directory, name it in the command itself — `git -C PATH \
                 diff`, or a path given to `Read`, `Grep` or `Glob` — rather than `cd`-ing to it \
                 first.",
                "When you want a shorter output, ask for a narrower command (`git diff --stat`, \
                 `git log --oneline -5`) rather than piping it into `head`.",
                "your answer",
            ),
        };
        Box::leak(
            format!(
                "Two things that are not exceptions. {dir} {narrow} And the `commands` field of \
                 {field} is a LIST and not a shell line: each item in it is ONE simple command, \
                 written the way you ran it, and the list itself is the separator — nothing in it \
                 needs a `;`."
            )
            .into_boxed_str(),
        )
    }
}

/// The exact text the gatekeeper is asked with: the brief, the placement, and the rules. The
/// brief is the only framing and it is there verbatim; the verdict is the `review_verdict`
/// call, and one simple command per call is the prompt's half of a rule the seat cannot refuse.
/// With no `review_` layer answering this is the whole prompt; [`review_prompt_with`] is the same
/// text with a layer's words where the policy stood.
pub fn review_prompt(req: &ReviewRequest) -> String {
    review_prompt_with(req, Door::Tool, None)
}

/// [`review_prompt`] for a reviewer that answers through `door` and with a `review_brief` layer's
/// answer. The facts - the ask, the branch, the head, the base, the tree - are the host's: a
/// layer says what the reviewer is told, never what it is told about. `shape.brief` replaces the
/// policy body (the host's own being the fallback a silent or trapping layer falls to),
/// `brief_add` is appended, and `require` becomes its rules.
pub fn review_prompt_with(
    req: &ReviewRequest,
    door: Door,
    shape: Option<&letibot_plugin::review::Brief>,
) -> String {
    // The revision the diffs name: the head under review when the queue bound one, else the
    // branch (see `ReviewRequest::head_sha`).
    let head = if req.head_sha.trim().is_empty() {
        req.branch.clone()
    } else {
        req.head_sha.clone()
    };
    let cwd = if req.cwd.trim().is_empty() {
        String::new()
    } else {
        format!(
            "- where:  {} — the repository; give it to `bash` as `cwd` (and to `read`/`grep` as \
             the path)\n",
            req.cwd
        )
    };
    // The row's own field, named only where it disagrees with the base the diff runs from. A
    // reviewer given two shas and no word about them reads the older one as the branch's base and
    // judges the target's own commits as though they were the author's work.
    let cut = if req.cut_from.trim().is_empty() || req.cut_from.trim() == req.base_sha.trim() {
        String::new()
    } else {
        format!(
            "- enqueued at: {cut_from}, which is where the row recorded the branch being cut. The \
             target has taken commits of its own since, so it is NOT the base your diff runs from; \
             the base above is.\n",
            cut_from = req.cut_from.trim()
        )
    };
    // The base line, and its range. Three shapes, and the label says which: a branch row whose
    // merge base git answered; a red-target row, whose base is the red commit's PARENT by design;
    // and a row where git could not answer at all. A cut sha printed under a merge-base label is
    // the confusion this prompt exists to end, so the label is only used when it is true.
    let (base_line, range_line) = if !req.base_sha.trim().is_empty() {
        (
            format!(
                "- base:   {} — `merge-base <branch> <target>` as of now\n",
                req.base_sha.trim()
            ),
            format!(
                "- range:  {}..{} — this branch's own work, and the whole of it. A commit outside \
                 this range is the target's own, and is not what this row is about.\n",
                req.base_sha.trim(),
                head
            ),
        )
    } else {
        (
            format!(
                "- base:   not a merge base. This row judges a red target, whose base is the red \
                 commit's own parent, or this daemon could not answer `merge-base <branch> \
                 <target>`. The row records {} as the point the branch was cut from.\n",
                req.cut_from.trim()
            ),
            format!(
                "- range:  {}..{} — the commits after the cut point, as far as this daemon can tell. \
                 Treat the list as the branch's work only after checking it.\n",
                req.cut_from.trim(),
                head
            ),
        )
    };
    let head_block = format!(
        "You are the gatekeeper. A subagent has finished work on a branch, and you \
         judge whether it may land. You were not given the subagent's report, and \
         you will not get one: you review the artifact against the ask, not the \
         story the author tells about it.\n\n\
         The ask, verbatim — this is what the work was for, and it is the only \
         framing you start from:\n\n\
         {brief}\n\n\
         The placement:\n\
         - branch: {branch}\n\
         - head:   {head} — the commit you judge; the queue lands only this one\n\
         {base_line}{range_line}\
         {cut}{cwd}\n{tests}",
        brief = req.brief,
        branch = req.branch,
        head = req.head_sha.trim(),
        tests = req.test_change_block(&head),
    );
    let body = match shape.and_then(|s| s.brief.as_deref()) {
        // A layer's words stand only where the reviewer can obey them: rules 4 and 5 are the
        // DOOR's, and a headless run has no `review_verdict` tool to be told to call.
        Some(body) if door == Door::Tool => body.to_string(),
        _ => native_policy(req, door),
    };
    let mut out = format!("{head_block}{body}");
    if let Some(add) = shape.and_then(|s| s.brief_add.as_deref())
        && !add.trim().is_empty()
    {
        out.push_str("\n\n");
        out.push_str(add.trim());
    }
    if let Some(shape) = shape
        && !shape.require.is_empty()
    {
        out.push_str(
            "\n\nThe queue requires this of a review, and a verdict that ignores it is not one it \
             accepts:\n",
        );
        for item in &shape.require {
            out.push_str(&format!("\n- {}", item.trim()));
        }
    }
    out
}

/// The policy body the host itself says: what a reviewer is for, the one-command rule, and the
/// references rule. The text a `plugins/builtin/review` layer says, kept here as the fallback
/// a layer that traps or stays silent falls to.
pub fn native_policy(req: &ReviewRequest, door: Door) -> String {
    let head = if req.head_sha.trim().is_empty() {
        req.branch.clone()
    } else {
        req.head_sha.clone()
    };
    // What a command is built from, and the rule that says so. A base that is empty here would spell
    // `git diff ...<head>`: in a reviewer's clone, which is at `<head>`, that is `HEAD...<head>` - an
    // empty diff, and an empty diff read as a small change. So the row's own cut point is used when
    // git named no merge base (a red target's is its head's parent), and with neither the reviewer is
    // pointed at the history instead of at a command that answers nothing (R537).
    let from = req.diff_from();
    let (first_rule, shapes) = if from.is_empty() {
        (
            format!(
                "Read the code. This row names no base to diff from, so `git log --oneline -20 \
                 {head}` and `git show SHA` are how the change is read; the files they name are \
                 the artifact."
            ),
            format!(
                "git log --oneline -20 {head}\n\
                 git show SHA\n\
                 rg PATTERN PATH\n\
                 cargo test -p CRATE TEST_NAME\n\n"
            ),
        )
    } else {
        (
            format!(
                "Read the code. `git diff {from}...{head}` is the change; the files it \
                 touches are the artifact."
            ),
            format!(
                "git diff {from}...{head}\n\
                 git diff --stat {from}...{head}\n\
                 git log --oneline -5 {from}..{head}\n\
                 git show SHA\n\
                 rg PATTERN PATH\n\
                 cargo test -p CRATE TEST_NAME\n\n"
            ),
        )
    };
    format!(
        "The rules:\n\
         1. {first_rule} Read them, and whatever they call.\n\
         2. Do not fix it. You have no write tool and you will not ask for one. A \
         reviewer that can edit becomes a second author, and then nobody reviewed.\n\
         3. Judge the artifact against the ask. The question is not \"is this good \
         code\" and not \"did the subagent do what it said it would do\"; it is \
         \"does this change do what the brief asked for, without breaking what was \
         already there\".\n\
         {fourth}\n\
         {fifth}\n\n\
         {shapes_head}\n\
         {shapes}\
         {after}\n\n\
         6. **Read the references, and say which.** When the change leans on an API, a \
         command's flags, a protocol, a file format or a spec, check the claim against the \
         source rather than against the code or your memory of it: `man CMD` and `CMD --help` \
         for a tool, the crate's or library's own docs and source for an API, and — when the \
         session seats them — `web_search` and `web_fetch` for upstream docs, RFCs, release \
         notes and the issue a change cites. You are encouraged to: a verdict that checked a \
         flag in its man page is worth more than one that trusted the diff. Name what you read \
         in `files` (a URL counts) and what it told you in `reasons`.\n\n\
         7. **The gate runs the suite; run a single named test only to prove or disprove a \
         specific claim.** Do not run the whole suite, a workspace build or a benchmark: this \
         seat refuses them, and a full run here dies at the seat's memory and time limits and \
         spends an attempt. Read the diff, the gate's recorded output when the ask carries it, \
         and the failing test's source.",
        first_rule = first_rule,
        shapes_head = ONE_COMMAND_SHAPES_HEAD,
        shapes = shapes,
        fourth = door.fourth(),
        fifth = door.fifth(),
        after = door.after_the_shapes(),
    )
}

/// `review_brief`'s seam: the layer that says what a reviewer is told of one entry, as the queue's
/// session holds it. A slot like [`crate::adjudicate::FloorHook`]'s, because the queue is built
/// before the daemon opens its layers, and a queue no layer serves composes the host's own prompt.
pub trait BriefHook: Send + Sync {
    /// The layer's answer, or `None` when no layer here answers `review_brief`.
    fn brief(&self, req: &ReviewRequest) -> Option<letibot_plugin::review::Brief>;
}

/// `review_verdict`'s seam: the floor a layer requires of a verdict - and never a way to reach one.
/// Asked once per verdict, from the queue's own stack.
pub trait VerdictHook: Send + Sync {
    /// The strictest rung a layer requires, or `None` when none answers.
    fn floor(&self, decision: Decision) -> Option<letibot_plugin::review::Floor>;
}

/// A verdict after the floor: the stricter of what the reviewer handed in and what a layer requires,
/// merged the one way two rungs combine. `reject` over an `accept` parks the branch; `accept` over a
/// `reject` changes nothing, which is the whole of *a floor can never raise a reject*.
pub fn floored(decision: Decision, floor: Option<letibot_plugin::review::Floor>) -> Decision {
    use letibot_plugin::review::Floor;
    let Some(floor) = floor else {
        return decision;
    };
    let was = Floor::parse(decision.as_str()).unwrap_or(Floor::Accept);
    Decision::parse(floor.strictest(was).as_str()).unwrap_or(decision)
}

/// The line that opens the block of example commands in [`review_prompt`]: the anchor the
/// tests parse that block back out by, so the writer and the reader cannot disagree about
/// where the list begins.
const ONE_COMMAND_SHAPES_HEAD: &str = "The shapes a review needs, one per line, and each line is ONE command with nothing \
     after it:";

/// The value on a line that begins with `label:`, or `None`. Case-insensitive on the label and
/// anchored at the start of the line, so a mention of the word in the reviewer's prose is not
/// the field. Shared with [`crate::notes_keeper::parse_report`], one reader for one shape.
pub(crate) fn label<'a>(line: &'a str, label: &str) -> Option<&'a str> {
    let t = line.trim_start();
    let (head, tail) = t.split_once(':')?;
    head.trim().eq_ignore_ascii_case(label).then(|| tail.trim())
}

/// One field's worth of bullets: a single line that carries several `- ` items, or one, and
/// `none` means nothing on [`commas`]' rule. Shared with [`crate::notes_keeper`].
pub(crate) fn bullets(v: &str) -> Vec<String> {
    let t = v.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for piece in t.split("- ") {
        let p = piece.trim();
        if !p.is_empty() {
            out.push(p.to_string());
        }
    }
    out
}

/// A comma-separated list, with `none` meaning nothing, which the prompt names as the way to
/// say I looked at nothing and which must not become a file called `none`. Shared with
/// [`crate::notes_keeper`].
pub(crate) fn commas(v: &str) -> Vec<String> {
    let t = v.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    t.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ReviewRequest {
        ReviewRequest {
            brief: "add a gatekeeper seat and a brief-first protocol".into(),
            branch: "agent/gatekeeper".into(),
            base_sha: "a4fbe70".into(),
            cut_from: String::new(),
            head_sha: String::new(),
            cwd: String::new(),
            test_changes: TestChanges::default(),
        }
    }

    /// The brief is the only framing, and it is there verbatim; the placement is named; and the
    /// prompt says the report is not given. The request has no field for a report, so the test
    /// asserts the stated negative rather than searching for one.
    #[test]
    fn the_prompt_carries_the_brief_verbatim_and_no_report() {
        let req = request();
        let p = review_prompt(&req);
        assert!(
            p.contains(&req.brief),
            "the brief must appear verbatim:\n{p}"
        );
        assert!(p.contains(&req.branch), "the branch must be named:\n{p}");
        assert!(p.contains(&req.base_sha), "the base must be named:\n{p}");
        assert!(
            p.contains("You were not given the subagent's report"),
            "the prompt must say the report is not given:\n{p}"
        );
    }

    /// The reviewer is told which commits are its to judge: the base is named as the merge base read
    /// NOW, and the range is the branch's own work with a sentence saying what a commit outside it is.
    /// Without that sentence a reviewer handed one sha and a range reads anything the target committed
    /// under the branch as the author's work - which is what cost a real review its verdict.
    #[test]
    fn the_prompt_names_the_merge_base_and_the_range_that_is_the_branchs_own_work() {
        let mut req = request();
        req.head_sha = "9f2c1ab".into();
        let p = review_prompt(&req);
        assert!(
            p.contains("`merge-base <branch> <target>` as of now"),
            "the base must be named as what git answers now, not as a sha from a row:\n{p}"
        );
        assert!(
            p.contains("- range:  a4fbe70..9f2c1ab"),
            "the range the reviewer is to read must be base..head:\n{p}"
        );
        assert!(
            p.contains("A commit outside this range is the target's own"),
            "the prompt must say what a commit outside the range is:\n{p}"
        );
    }

    /// The row's own `base_sha` is said only where it disagrees with the base the diff runs from, and
    /// said as the older fact. Two shas with no word about them is a reviewer choosing between them.
    #[test]
    fn the_rows_own_cut_sha_is_said_only_where_it_is_a_different_commit() {
        let mut req = request();
        req.base_sha = "7d1a002".into();
        req.cut_from = "a4fbe70".into();
        let p = review_prompt(&req);
        assert!(
            p.contains("- enqueued at: a4fbe70"),
            "a row whose base has been overtaken must say so:\n{p}"
        );
        assert!(
            p.contains("it is NOT the base your diff runs from"),
            "and must say which of the two is not the base:\n{p}"
        );
        // Where the two are the same commit, or the row recorded nothing, the line is not there: a
        // reviewer told about a difference that is not one looks for it.
        for cut in ["", "  ", "7d1a002"] {
            req.cut_from = cut.into();
            let p = review_prompt(&req);
            assert!(
                !p.contains("enqueued at"),
                "no line about a cut that is the base itself ({cut:?}):\n{p}"
            );
        }
    }

    /// A row with no merge base still has a base to diff from, and every command the reviewer is
    /// handed says it: a red target's own row records the head's parent, and `git diff ...<head>` in
    /// a clone that IS at `<head>` is an empty diff read as a small change (R537).
    #[test]
    fn a_row_with_no_merge_base_still_spells_the_base_it_has_in_its_commands() {
        let mut req = request();
        req.base_sha = String::new();
        req.cut_from = "ec3cb01e8a6f^".into();
        req.head_sha = "ec3cb01e8a6f".into();
        let p = review_prompt(&req);
        assert!(
            p.contains("git diff ec3cb01e8a6f^...ec3cb01e8a6f")
                && p.contains("git diff --stat ec3cb01e8a6f^...ec3cb01e8a6f")
                && p.contains("git log --oneline -5 ec3cb01e8a6f^..ec3cb01e8a6f"),
            "the commands run from the row's own base:\n{p}"
        );
        assert!(
            !p.contains("git diff ..."),
            "and none of them is the empty spelling that answers nothing:\n{p}"
        );
        // The verdict a reviewer hands in names that same base, not a blank.
        let v = Verdict::for_request(&req, Decision::Accept, Vec::new(), LookedAt::default());
        assert_eq!(v.base_sha, "ec3cb01e8a6f^", "the verdict names the base");
        assert!(
            v.render().contains("base     ec3cb01e8a6f^"),
            "{}",
            v.render()
        );
        // With neither a merge base nor a cut point there is no command to spell, and the rule says
        // where the change is read instead.
        req.cut_from = String::new();
        let p = review_prompt(&req);
        assert!(
            p.contains("This row names no base to diff from")
                && p.contains("git log --oneline -20 ec3cb01e8a6f"),
            "the history, not a diff that answers nothing:\n{p}"
        );
        assert!(
            !p.lines().any(|l| l.starts_with("git diff")),
            "no shape handed over is a diff against nothing (the door's own prose may name one \
             as an example):\n{p}"
        );
    }

    /// The verdict names the branch and base it judged, and what it looked at.
    #[test]
    fn the_verdict_names_the_branch_the_base_and_what_it_saw() {
        let req = request();
        let v = Verdict::for_request(
            &req,
            Decision::Reject,
            vec!["the brief asked for X; the change does Y".into()],
            LookedAt {
                files: vec!["crates/tools/src/gatekeeper.rs".into()],
                commands: vec!["git diff a4fbe70...agent/gatekeeper".into()],
            },
        );
        let r = v.render();
        assert!(r.contains("agent/gatekeeper"), "{r}");
        assert!(r.contains("a4fbe70"), "{r}");
        assert!(r.contains("reject"), "{r}");
        assert!(r.contains("crates/tools/src/gatekeeper.rs"), "{r}");
        assert!(r.contains("git diff a4fbe70...agent/gatekeeper"), "{r}");
    }

    /// The prompt names the door the verdict goes through, and its three words: the tool's name,
    /// the closed set and the fields the call takes. A prompt naming none of them would leave a
    /// reviewer with the only door it holds and no way to know it is the answer.
    #[test]
    fn the_prompt_names_the_door_the_verdict_goes_through() {
        let p = review_prompt(&request());
        assert!(
            p.contains("review_verdict"),
            "the reviewer must be told the tool its verdict goes through:\n{p}"
        );
        for word in ["`accept`", "`reject`", "`needs_human`"] {
            assert!(p.contains(word), "the prompt must name `{word}`:\n{p}");
        }
        for field in ["`reasons`", "`files`", "`commands`"] {
            assert!(p.contains(field), "the prompt must name `{field}`:\n{p}");
        }
        assert!(
            p.contains("has judged nothing"),
            "and what a reply that never made the call means:\n{p}"
        );
        // No answer block: a second spelling of the answer is a second answer, and a reviewer
        // that wrote a block instead of calling the tool would have judged nothing.
        for gone in ["verdict:", "reasons:", "files:", "commands:"] {
            assert!(
                !p.contains(gone),
                "the prompt still asks for the closing block (`{gone}`), which nothing reads \
                 any more:\n{p}"
            );
        }
    }

    /// The prompt states the rule that decides whether a review can run at all: one simple
    /// command per call, every shape that breaks it, and the reason. Asserted as strings on the
    /// rendered prompt, so the demand cannot be dropped in an edit.
    #[test]
    fn the_prompt_demands_one_simple_command_per_call_and_says_why() {
        let p = review_prompt(&request());
        for want in [
            "One command per call",
            "no `&&`",
            "no `;`",
            "no `|`",
            "no `>` or `<` to a file",
            "no `$(…)` or backticks",
            "no `cd`-then-command",
            "a card for a person",
            "cannot run unattended",
        ] {
            assert!(p.contains(want), "the prompt must state `{want}`:\n{p}");
        }
        // The two substitutions a reviewer reaches for a compound command to get, each named
        // where it would look for it.
        assert!(p.contains("`bash` takes a `cwd`"), "{p}");
        assert!(p.contains("rather than piping it into `head`"), "{p}");
        // And the `commands` list is named as a list, so the rule above cannot be read as
        // forbidding the evidence field it sits beside: the field is a list of simple commands
        // and needs no separator, which is the one `;` a reader might have expected.
        assert!(p.contains("is a LIST and not a shell line"), "{p}");
    }

    /// The command shapes the prompt states, read back out of the prompt's own text: the
    /// non-empty lines that follow `ONE_COMMAND_SHAPES_HEAD`, trimmed. Parsed rather than taken
    /// from a constant, since a test that read the writer's own list would pass on anything.
    fn stated_command_shapes(prompt: &str) -> Vec<String> {
        let mut lines = prompt
            .lines()
            .skip_while(|l| l.trim() != ONE_COMMAND_SHAPES_HEAD);
        lines.next(); // the head itself
        lines
            .map(str::trim)
            .take_while(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Every command the prompt states is one simple command, and the seed rules admit it. A
    /// substitution, a redirection, a group or a `&&`/`;`/`|` is exactly what the matcher refuses
    /// to split, and an example the seed does not preapprove costs a person a card.
    #[test]
    fn every_shape_the_prompt_states_is_one_simple_command_and_costs_no_card() {
        let shapes = stated_command_shapes(&review_prompt(&request()));
        assert!(
            shapes.len() >= 4,
            "the prompt must state the shapes a review needs, one per line: {shapes:?}"
        );
        for shape in &shapes {
            for bad in ["&&", ";", "|", ">", "<", "$(", "`"] {
                assert!(
                    !shape.contains(bad),
                    "the prompt states `{shape}`, which carries `{bad}` — a compound command \
                     is a card for a person. The stated shapes were: {shapes:?}"
                );
            }
        }
        let seed = crate::permission::seed();
        for shape in &shapes {
            assert_eq!(
                crate::permission::evaluate_bash(shape, &[&seed]),
                crate::permission::Action::Allow,
                "`{shape}` is not preapproved by the seed, so a review that runs it is a \
                 permission card — which is the defect this prompt rule exists to close"
            );
        }
    }

    /// Both doors' briefs say the gate runs the suite, and the shapes name one test, not a crate.
    #[test]
    fn the_brief_says_the_gate_runs_the_suite() {
        for door in [Door::Tool, Door::StructuredOutput] {
            let p = review_prompt_with(&request(), door, None).to_lowercase();
            assert!(
                p.contains(
                    "the gate runs the suite; run a single named test only to prove or \
                            disprove a specific claim"
                ),
                "{p}"
            );
        }
        let shapes = stated_command_shapes(&review_prompt(&request()));
        assert!(
            shapes.iter().any(|s| s == "cargo test -p CRATE TEST_NAME"),
            "{shapes:?}"
        );
    }

    /// The closed set is closed, and one word out is not a verdict. Reading an unknown word as
    /// `accept` would land a branch nobody accepted, so there is one answer per word and `None`
    /// for everything else.
    #[test]
    fn the_decision_words_are_a_closed_set() {
        for d in Decision::ALL {
            assert_eq!(Decision::parse(d.as_str()), Some(d));
        }
        assert_eq!(Decision::ALL.len(), 3, "the set has one word per decision");
        assert_eq!(Decision::parse("Accept"), None, "the words are exact");
        assert_eq!(Decision::parse("maybe"), None);
        assert_eq!(Decision::parse(""), None);
    }
}

/// The heading the merge gate lives under, in the repository's `AGENTS.md`. A section rather
/// than a file of its own, because that file is already the one agents and people both read
/// about how a project is worked on.
pub const MERGE_GATE_HEADING: &str = "Merge gate";

/// The heading a project writes when its gate has two tiers: what a branch must pass to land.
/// Absent, `Merge gate` is this tier, and a project that declares nothing new behaves as before.
pub const QUICK_GATE_HEADING: &str = "Quick gate";

/// And what `main`'s health is judged by after the landings. Absent, `Merge gate` is this tier too.
pub const FULL_GATE_HEADING: &str = "Full gate";

/// Which of the two tiers a gate is - the one a branch waits for, and the one the target's own
/// tip is judged by afterwards. One name per tier, because the rows and the sentences that
/// report them must not be spelled differently in five places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Before landing, with the review: the branch is checked on its own.
    Quick,
    /// After landing, on the target's tip: one run covers every landing since the last judged one.
    Full,
}

impl Tier {
    /// The word a row says: `quick`, `full`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Tier::Quick => "quick",
            Tier::Full => "full",
        }
    }

    /// Its heading in `AGENTS.md`.
    pub fn heading(&self) -> &'static str {
        match self {
            Tier::Quick => QUICK_GATE_HEADING,
            Tier::Full => FULL_GATE_HEADING,
        }
    }
}

/// A project's gate, both tiers, as its `AGENTS.md` declares it. `quick` and `full` are never
/// empty: a missing tier falls back to the other one, and then to `Merge gate`, so an `AGENTS.md`
/// with one section means exactly what it always did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Gates {
    pub quick: Vec<String>,
    pub full: Vec<String>,
    /// Whether `Quick gate`/`Full gate` were declared at all - what decides whether the queue says
    /// two tiers or one, and whether a landing's gate is also the target's.
    pub two_tiers: bool,
}

impl Gates {
    /// The steps of one tier.
    pub fn steps(&self, tier: Tier) -> &[String] {
        match tier {
            Tier::Quick => &self.quick,
            Tier::Full => &self.full,
        }
    }

    /// The gate as one list: the quick tier, which is what a single-tier project has.
    pub fn only(&self) -> Vec<String> {
        self.quick.clone()
    }
}

/// A project's gate out of its `AGENTS.md`: each heading's first fenced block, then the fallbacks
/// above. `None` when the file declares no gate at all, which is the queue's "nothing lands" case.
pub fn parse_gates(md: &str) -> Option<Gates> {
    let merge = parse_merge_gate(md);
    let quick = gate_section(md, QUICK_GATE_HEADING);
    let full = gate_section(md, FULL_GATE_HEADING);
    let two_tiers = quick.is_some() || full.is_some();
    let (quick, full) = match (quick, full) {
        (Some(q), Some(f)) => (q, f),
        // One tier declared: the other is what the declared one is, because a tier nobody wrote is
        // not a tier nobody judges - it is the same gate under the old name.
        (Some(q), None) => {
            let full = merge.clone().unwrap_or_else(|| q.clone());
            (q, full)
        }
        (None, Some(f)) => {
            let quick = merge.clone().unwrap_or_else(|| f.clone());
            (quick, f)
        }
        (None, None) => {
            let steps = merge?;
            (steps.clone(), steps)
        }
    };
    Some(Gates {
        quick,
        full,
        two_tiers,
    })
}

/// The gate's steps, out of an `AGENTS.md`: the first fenced block under a `Merge gate` heading
/// (any level, any case), one command per line; blank lines and `#` comments skipped. The block
/// ends at its closing fence and the search at the next heading of the same level.
pub fn parse_merge_gate(md: &str) -> Option<Vec<String>> {
    gate_section(md, MERGE_GATE_HEADING)
}

/// One `## <heading>` section's fenced block, for any of the three headings the gate has. The
/// reading below is the whole of it: the queue, `scripts/gate-steps.sh` and the merge-gate tool
/// all go through here, so one section cannot be read two ways.
pub fn gate_section(md: &str, wanted: &str) -> Option<Vec<String>> {
    let heading = |line: &str| -> Option<(usize, String)> {
        let t = line.trim_start();
        let level = t.chars().take_while(|c| *c == '#').count();
        (level > 0 && t[level..].starts_with(' ')).then(|| {
            (
                level,
                t[level..].trim().trim_end_matches('#').trim().to_string(),
            )
        })
    };
    let mut lines = md.lines();
    let level = loop {
        let line = lines.next()?;
        if let Some((level, title)) = heading(line)
            && title.eq_ignore_ascii_case(wanted)
        {
            break level;
        }
    };
    let mut steps = Vec::new();
    // Which fence is open, and whether its info string says the block is a shell: a gate tagged
    // ```toml is a sample of something else and is skipped, not read as commands.
    let mut fence: Option<(&str, bool)> = None;
    for line in lines {
        let t = line.trim();
        match fence {
            None => {
                if let Some((l, _)) = heading(line)
                    && l <= level
                {
                    return None;
                }
                if let Some(f) = ["```", "~~~"].into_iter().find(|f| t.starts_with(f)) {
                    fence = Some((f, is_a_shell(t.trim_start_matches(f).trim())));
                }
            }
            Some((f, shell)) => {
                if t.starts_with(f) {
                    break;
                }
                if shell && !t.is_empty() && !t.starts_with('#') {
                    steps.push(t.to_string());
                }
            }
        }
    }
    (!steps.is_empty()).then_some(steps)
}

/// Does a fence's info string name a shell, or name nothing? An untagged block is the common
/// spelling and stays readable; `toml`, `text`, `json` and the rest are not the gate's language.
fn is_a_shell(info: &str) -> bool {
    let word = info
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        word.as_str(),
        "" | "sh" | "shell" | "bash" | "zsh" | "console" | "shell-session"
    )
}

/// The section, written, for what [`parse_merge_gate`] reads back, for an agent to put into
/// `AGENTS.md` once the operator has chosen.
pub fn merge_gate_section(steps: &[String]) -> String {
    format!(
        "## {MERGE_GATE_HEADING}\n\n\
         The merge queue runs these in a branch's worktree, after rebasing it onto `main` and \
         before landing it; the first that fails parks the branch. Read from `main`'s copy of \
         this file, so a branch cannot change its own gate.\n\n\
         ```sh\n{}\n```\n",
        steps.join("\n")
    )
}

#[cfg(test)]
mod merge_gate_section {
    use super::*;

    #[test]
    fn the_gate_is_the_first_block_under_its_heading() {
        let md = "# Project\n\nSome text.\n\n```sh\nnot this\n```\n\n## Merge gate\n\nWhy.\n\n\
                  ```sh\n# fmt first\nmake fmt-check\n\nmake test\n```\n\n```sh\nnor this\n```\n";
        assert_eq!(
            parse_merge_gate(md),
            Some(vec!["make fmt-check".into(), "make test".into()])
        );
        // Written and read back.
        let steps = vec!["cargo test --workspace".to_string()];
        assert_eq!(parse_merge_gate(&merge_gate_section(&steps)), Some(steps));
    }

    /// The block's info string says what it is: a section whose first block is a `toml` or `text`
    /// sample declares no gate, and an untagged or `sh`-tagged one does.
    #[test]
    fn a_gate_block_in_another_language_is_not_the_gate() {
        assert_eq!(
            parse_merge_gate("## Merge gate\n\n```toml\n[queue]\ngate_host = \"m1\"\n```\n"),
            None,
            "a toml sample is not a command"
        );
        assert_eq!(
            parse_merge_gate("## Merge gate\n\n```\nmake test\n```\n"),
            Some(vec!["make test".into()]),
            "an untagged block is a shell block"
        );
        assert_eq!(
            parse_merge_gate("## Merge gate\n\n```bash\nmake test\n```\n"),
            Some(vec!["make test".into()])
        );
        assert_eq!(
            parse_merge_gate("## Merge gate\n\n```sh title=\"the gate\"\nmake test\n```\n"),
            Some(vec!["make test".into()]),
            "a fence may carry a title after its language"
        );
    }

    #[test]
    fn no_section_or_an_empty_block_is_no_gate() {
        assert_eq!(
            parse_merge_gate("# Project\n\n```sh\nmake test\n```\n"),
            None
        );
        assert_eq!(
            parse_merge_gate("## Merge gate\n\n```sh\n# nothing\n```\n"),
            None
        );
        // A block past the next heading is another section's.
        assert_eq!(
            parse_merge_gate("## Merge gate\n\nTBD\n\n## Other\n\n```sh\nmake test\n```\n"),
            None
        );
        // Any level, any case, tildes too.
        assert_eq!(
            parse_merge_gate("### merge GATE\n~~~\ngo test ./...\n~~~\n"),
            Some(vec!["go test ./...".into()])
        );
    }

    /// A project with one section is the project it always was: that section is both tiers.
    #[test]
    fn one_section_is_both_tiers() {
        let one = parse_gates("## Merge gate\n\n```sh\nmake test\n```\n").unwrap();
        assert_eq!(one.quick, vec!["make test".to_string()]);
        assert_eq!(one.full, one.quick, "the same gate judges main");
        assert!(!one.two_tiers, "and the queue says one gate, as before");
        assert_eq!(one.steps(Tier::Quick), one.steps(Tier::Full));
    }

    /// Two sections: a branch waits for the cheap one, main is judged by the long one.
    #[test]
    fn two_sections_are_the_two_tiers() {
        let md = "## Quick gate\n\n```sh\ncargo check\n```\n\n## Full gate\n\n```sh\n\
                  cargo nextest run\n```\n\n## Merge gate\n\n```sh\nneither\n```\n";
        let g = parse_gates(md).unwrap();
        assert_eq!(g.quick, vec!["cargo check".to_string()]);
        assert_eq!(g.full, vec!["cargo nextest run".to_string()]);
        assert!(g.two_tiers);
        assert_eq!(Tier::Quick.heading(), "Quick gate");
        assert_eq!(Tier::Full.as_str(), "full");
        assert_eq!(g.steps(Tier::Full), ["cargo nextest run"]);
    }

    /// One tier named and the other not: the unnamed one is `Merge gate` when the file has one,
    /// and otherwise the tier that is there. It is never empty, because an empty tier would be a
    /// gate that judges nothing while its row says green.
    #[test]
    fn a_missing_tier_is_the_merge_gate_then_the_other_tier() {
        let one_fence = "## Quick gate\n\n```sh\ncargo check\n```\n";
        let g = parse_gates(one_fence).unwrap();
        assert_eq!(g.quick, g.full, "quick is the only gate, so it is both");

        let with_merge = "## Merge gate\n\n```sh\nmake test\n```\n\n## Quick gate\n\n```sh\n\
                          make fast\n```\n";
        let g = parse_gates(with_merge).unwrap();
        assert_eq!(g.quick, vec!["make fast".to_string()]);
        assert_eq!(
            g.full,
            vec!["make test".to_string()],
            "the merge gate is main's"
        );

        let full_only = "## Full gate\n\n```sh\nmake slow\n```\n";
        let g = parse_gates(full_only).unwrap();
        assert_eq!(g.quick, g.full);
        assert!(g.two_tiers);
    }

    /// No section anywhere is no gate, and a `Quick gate` empty of commands is no section.
    #[test]
    fn a_file_with_no_gate_has_no_tiers_either() {
        assert_eq!(parse_gates("# Project\n\nHello.\n"), None);
        assert_eq!(
            parse_gates("## Quick gate\n\n```sh\n# nothing\n```\n"),
            None
        );
    }
}
