//! `digest`: send a large finding to a subagent and get back the answer, which is the size of an answer.
//!
//! A sweep routinely matches more than the window it is read into, so `digest` re-runs the search
//! and folds its chunks through a subagent; the bytes never cross this context.
//!
//! ```text
//!   transcript(match: "compaction")  ->  412 matched, 12 shown, and an offer
//!   digest(match: "compaction", question: "why did the summary get discarded?")
//!                                    ->  one paragraph, 412 rows read by someone else
//! ```
//!
//! Folding, not map-reduce, oldest-first: each chunk is answered with the previous conclusions in hand.
//!
//! A question about a sweep that matched hundreds of rows is read one of two ways (R459). Every
//! matched row is folded; or, where the box has a second similarity tier, the question is ranked
//! against the rows and only the most alike are read, in one pass. The fold is the fallback and the
//! default: no tier, a ranking that does not separate from the rows under the cut, or `all: true`.
//!
//! It does not answer from its own knowledge: a subagent that found nothing says so, and this tool
//! passes that through.
//!
//! A ctrl-o mid-fold moves the parts not yet read to a job of the session's own table (R449): the
//! turn goes on, and the answer arrives as that job's settlement, the way a promoted command's
//! output does.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_embeddings::TierError;
use serde_json::Value;

use crate::exec::jobs::Capture;
use crate::exec::{Aggregate, JobId, JobState, OutputSlice, ProcessHost, Reaped};
use crate::runtime::{Invocation, InvokeCtx, Tool, WantedNow};
use crate::schema::{Access, ToolSchema};

use super::task::{TaskRunner, TaskSpec, TaskStatus};
use super::transcript::{TranscriptQuery, TranscriptSource};
use crate::similarity::{Corpus, Tier, bounded};

/// One fold step: a subagent reads `chunk` and updates `so_far`. A trait rather than a
/// `TaskRunner` call so the daemon can run the fold however it likes without this file knowing;
/// [`SubagentDigest`] is the one that ships, over the `task` seam.
pub trait DigestRunner: Send + Sync {
    /// `so_far` is empty on the first chunk. Returns what is now known.
    fn fold(
        &self,
        question: &str,
        so_far: &str,
        chunk: &str,
        n: usize,
        of: usize,
    ) -> Result<String, String>;

    /// Whether a fold can start at all, asked once before the rows are split.
    fn ready(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The roles a seat may start, read per call: a profile edited between two digests is in force
/// for the second, as it is for `task`.
pub type StartableRoles = Arc<dyn Fn() -> Vec<crate::profiles::Profile> + Send + Sync>;

/// The part reader's role among those this seat may start: `researcher`, else `explore`, else
/// the narrowest role whose profile denies writes. Never `coder`: the reader is also seated
/// `read-only`, but its role must not be one whose purpose is editing.
pub fn part_reader_role(startable: &[crate::profiles::Profile]) -> Result<String, String> {
    use crate::schema::Access;
    for preferred in ["researcher", "explore"] {
        if startable.iter().any(|p| p.name == preferred) {
            return Ok(preferred.to_string());
        }
    }
    let denies = |p: &crate::profiles::Profile| p.access.as_ref().map_or(0, |a| a.deny.len());
    startable
        .iter()
        .filter(|p| p.name != "coder")
        .filter(|p| {
            p.access
                .as_ref()
                .is_some_and(|a| a.deny.contains(&Access::Write))
        })
        .min_by_key(|p| {
            (
                std::cmp::Reverse(denies(p)),
                p.tools.as_ref().map_or(usize::MAX, Vec::len),
                p.name.clone(),
            )
        })
        .map(|p| p.name.clone())
        .ok_or_else(|| {
            let names: Vec<&str> = startable.iter().map(|p| p.name.as_str()).collect();
            format!(
                "this seat can start no read-only role to read the parts (it can start: {}), \
                 so nothing was split or read. A profile that lists `researcher` or `explore` \
                 in its `subagents:` can digest.",
                if names.is_empty() {
                    "none".to_string()
                } else {
                    names.join(", ")
                }
            )
        })
}

/// What every part reader's brief says of itself, after its part number - the words
/// [`is_part_reader_brief`] knows a reader by.
const PART_READER_SAYS: &str = "of a longer body of text on somebody else's behalf.";

/// Whether a subagent's brief is a `digest` part reader's - how a record written before
/// helpers were marked ([`TaskSpec::helper`]) is still known for one: *"You are reading part 3 of
/// 12 of a longer body of text on somebody else's behalf."*
pub fn is_part_reader_brief(prompt: &str) -> bool {
    let Some(rest) = prompt.strip_prefix("You are reading part ") else {
        return false;
    };
    let head = rest.lines().next().unwrap_or("");
    let Some((n, rest)) = head.split_once(" of ") else {
        return false;
    };
    let Some((of, rest)) = rest.split_once(' ') else {
        return false;
    };
    n.parse::<usize>().is_ok() && of.parse::<usize>().is_ok() && rest.starts_with(PART_READER_SAYS)
}

/// The shipping fold: one subagent per chunk, over [`TaskRunner`]. A child per chunk because
/// `TaskRunner` is start-then-collect and cannot hand a child a second prompt, each seated
/// `read-only`: a digest that could write is a summariser that can edit what it summarises.
pub struct SubagentDigest {
    runner: Arc<dyn TaskRunner>,
    /// How long one chunk may take before the fold gives up and reports what it
    /// has. Generous: the child is reading, not searching.
    per_chunk: std::time::Duration,
    /// `None` is a runner with no role list, which starts `researcher`.
    roles: Option<StartableRoles>,
}

impl SubagentDigest {
    pub fn new(runner: Arc<dyn TaskRunner>) -> Self {
        SubagentDigest {
            runner,
            per_chunk: std::time::Duration::from_secs(300),
            roles: None,
        }
    }

    /// The reader is chosen from what this seat may start, since the spawn refuses any other
    /// role and a helper is not exempt from the seat's profile.
    pub fn with_roles(mut self, roles: StartableRoles) -> Self {
        self.roles = Some(roles);
        self
    }

    fn reader(&self) -> Result<String, String> {
        match &self.roles {
            None => Ok("researcher".into()),
            Some(roles) => part_reader_role(&roles()),
        }
    }

    pub fn with_timeout(mut self, per_chunk: std::time::Duration) -> Self {
        self.per_chunk = per_chunk;
        self
    }
}

impl DigestRunner for SubagentDigest {
    fn ready(&self) -> Result<(), String> {
        self.reader().map(|_| ())
    }

    fn fold(
        &self,
        question: &str,
        so_far: &str,
        chunk: &str,
        n: usize,
        of: usize,
    ) -> Result<String, String> {
        let prompt = format!(
            "You are reading part {n} of {of} {PART_READER_SAYS} They asked:\n\n  \
             {question}\n\n{}\
             Answer ONLY from the text below. If this part does not bear on the \
             question, say so in one line and repeat what was already known — do not \
             pad, and do not answer from your own knowledge. Quote the exact words \
             where the text settles something.\n\n\
             ----- part {n} of {of} -----\n{chunk}\n----- end -----",
            if so_far.is_empty() {
                String::new()
            } else {
                format!(
                    "What the earlier parts established, which you are updating rather \
                     than replacing:\n\n{so_far}\n\n"
                )
            },
        );
        let spec = TaskSpec {
            role: self.reader()?,
            downgrade: crate::schema::Downgrade::parse("read-only").unwrap_or_default(),
            // This tool's helper, not the model's child: its answer is read right here and
            // nowhere else, so a daemon restart must neither resume it nor hand its answer to the
            // model as news (see [`TaskSpec::helper`]).
            helper: true,
            // Named for what it is, and made unique among the session's children by the
            // runner (`-2` for a second digest's part 1). Every part read under the prompt's own
            // derivation, `you-are-reading-part`, so twelve parts answered to one name.
            slug: Some(format!("read-part-{n}-of-{of}")),
            ..Default::default()
        };
        let handle = self.runner.start(&prompt, &spec)?;
        let status = self.runner.collect(&handle, self.per_chunk);
        if matches!(
            status,
            TaskStatus::Done { .. } | TaskStatus::Failed { .. } | TaskStatus::Killed { .. }
        ) {
            self.runner.consumed(&handle);
        }
        match status {
            TaskStatus::Done { answer, .. } => Ok(answer),
            TaskStatus::Failed { why } => Err(format!("part {n} of {of}: {why}")),
            // A part whose own job was killed under it read what it read: a digest made of
            // that part is a digest over a failure, so it is refused with the reason.
            TaskStatus::Killed { why, .. } => Err(format!("part {n} of {of}: {why}")),
            TaskStatus::Running { .. } => Err(format!(
                "part {n} of {of} was still running after {}s",
                self.per_chunk.as_secs()
            )),
            TaskStatus::Unknown => Err(format!(
                "part {n} of {of}: the subagent `{handle}` was started and then could \
                 not be found, so nothing read it"
            )),
        }
    }
}

/// No runner: refuse by name. A digest that quietly answered from the caller's own
/// model would be this tool doing the exact thing it exists to avoid.
pub struct NoDigest;

impl DigestRunner for NoDigest {
    fn fold(&self, _: &str, _: &str, _: &str, _: usize, _: usize) -> Result<String, String> {
        // No price on the read: asking a model to weigh a call against its own context is the
        // arithmetic the base prompt forbids. What the door does is the sentence.
        Err(
            "no subagent runner is installed in this session, so there is nobody to \
             read the findings. `transcript` with a `limit` still works: it returns the \
             rows themselves."
                .into(),
        )
    }
}

pub struct DigestTool {
    src: Arc<dyn TranscriptSource>,
    runner: Arc<dyn DigestRunner>,
    /// The box's second similarity tier, when it has one: the rows are ranked by their meaning
    /// against the question, the same `Tier` a note or a skill is scored through.
    tier: Option<Tier>,
}

impl DigestTool {
    pub fn new(src: Arc<dyn TranscriptSource>, runner: Arc<dyn DigestRunner>) -> Self {
        DigestTool {
            src,
            runner,
            tier: None,
        }
    }

    /// Rank the matched rows against the question with the box's second tier, so a sweep that
    /// matched hundreds of rows is read from the ones the question is about (R459). Without one
    /// every matched row is folded, which is also what a ranking that does not separate gets.
    pub fn with_tier(mut self, tier: Option<Tier>) -> Self {
        self.tier = tier;
        self
    }
}

/// Bytes of findings per subagent prompt. Sized so a chunk plus the question plus
/// the running answer sits well inside a small model's window - the child doing
/// the reading is not necessarily the model doing the asking.
const CHUNK: usize = 24_000;
/// The most chunks one call will fold. A bigger sweep is reported with what it covered, not
/// silently half-read: an answer about the first third of a conversation reads as the whole.
const MAX_CHUNKS: usize = 24;
/// Rows the search may pull. High - the point is to read everything - but finite,
/// so a `match`-less call on a huge session is bounded rather than unbounded.
const MAX_ROWS: usize = 4_000;

impl Tool for DigestTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "digest",
            "ASK A QUESTION ABOUT MORE TRANSCRIPT THAN FITS IN YOUR CONTEXT. Takes the \
             same predicates as `transcript` — `match`, `kind`, `tool`, `last`, \
             `session`, `history` — plus `question`. It re-runs the search, and either \
             streams every matching row to a subagent in order, or ranks the rows against \
             the question by meaning and reads only the ones it ranks highest. It returns \
             what the subagent concluded. The rows never enter your context: you pay \
             for the answer, not the conversation. Use it whenever `transcript` \
             reports more matches than it showed, and whenever the question is \
             \"what happened\" rather than \"find me this line\".",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "What you want to know. Be specific — the subagent sees this and the rows, and nothing else about why you are asking."
                    },
                    "match": {"type": "string", "description": "Text to look for, case-insensitive. Omit to digest every row in scope."},
                    "kind": {"type": "string", "description": "user, assistant, reasoning, tool_result, system, mark — comma-separated for several."},
                    "tool": {"type": "string", "description": "For tool_result rows: which tool produced them."},
                    "last": {"type": "integer", "description": "Only the newest N rows."},
                    "session": {"type": "string", "description": "Another session, by id or part of its title. Defaults to this one."},
                    "history": {"type": "boolean", "description": "Walk back into transcripts this session forked from. Default true."},
                    "all": {"type": "boolean", "description": "Read every matched row instead of the ones the question ranks highest. The ranked read is the default where the box has an embedding tier; this is the way back to the whole fold."},
                    "top": {"type": "integer", "description": "How many rows the ranked read keeps, between 30 and 50. Default 40."}
                },
                "required": ["question"]
            }),
            // `Session`, like `task`: it runs no host command itself, and the child's
            // own gate governs whatever the child does.
            Access::Session,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(question) = args
            .get("question")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|q| !q.is_empty())
        else {
            return Invocation::failed(
                "digest needs a question",
                "Give `question` the thing you want to know — the subagent sees it and \
                 the rows, and nothing else. Without one there is nothing to read FOR, \
                 and a summary of a conversation with no question in front of it is \
                 the conversation again, longer."
                    .to_string(),
            );
        };

        if let Err(why) = self.runner.ready() {
            return Invocation::failed(
                format!("digest cannot start: {why}"),
                "Nothing was read and no subagent was started.".to_string(),
            );
        }

        let s = |k: &str| {
            args.get(k)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        let q = TranscriptQuery {
            session: s("session"),
            matching: s("match"),
            kinds: s("kind")
                .map(|k| {
                    k.split(',')
                        .map(|p| p.trim().to_ascii_lowercase())
                        .filter(|p| !p.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            tool: s("tool"),
            last: args
                .get("last")
                .and_then(|v| v.as_u64())
                .map(|v| u32::try_from(v).unwrap_or(u32::MAX)),
            history: args
                .get("history")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            limit: MAX_ROWS,
            ..Default::default()
        };

        let hits = match self.src.find(&q) {
            Ok(h) => h,
            Err(e) => {
                return Invocation::failed(
                    e,
                    "Nothing was read and no subagent was started.".to_string(),
                );
            }
        };
        if hits.rows.is_empty() {
            return Invocation::ok(format!(
                "nothing matched, so there was nothing to digest and no subagent was \
                 started. {} row(s) were searched across {} transcript(s) of session \
                 {}. Call `transcript` with the same predicates for the miss report — \
                 it names which predicate excluded what.",
                hits.scanned,
                hits.chain.len(),
                hits.session_id
            ));
        }

        // Oldest first: a conversation read backwards states its conclusions before
        // the things that caused them, and the fold is cumulative.
        let mut rows = hits.rows.clone();
        rows.sort_by_key(|r| (std::cmp::Reverse(r.generation), r.seq));

        // Ranked or whole (R459). The fold reads every matched row, a part per chunk, and a
        // question about a sweep that matched hundreds is minutes of serial reads. Where the box
        // has a second tier, the question is asked of the rows and only the ones it ranks highest
        // are read; every other case keeps the fold.
        let most = keep_top(args);
        let asked_top = args.get("top").is_some();
        let reading = if args.get("all").and_then(|v| v.as_bool()).unwrap_or(false) {
            Reading::All(Some(
                "`all: true` was asked for, so every matched row was read instead of the ones \
                 the question ranks highest."
                    .to_string(),
            ))
        } else if rows.len() <= most {
            Reading::All(asked_top.then(|| {
                format!(
                    "only {} row(s) matched, which is no more than the {most} a ranked read \
                     keeps, so all of them were read.",
                    rows.len()
                )
            }))
        } else {
            match self
                .tier
                .as_ref()
                .map(|tier| rank_rows(&rows, question, tier, most))
            {
                None => Reading::All(asked_top.then(|| {
                    "this box has no second similarity tier, so `top` had nothing to rank the \
                     rows with, and every matched row was read."
                        .to_string()
                })),
                Some(Ok(Ranked::Kept(kept_rows))) => {
                    let of = rows.len();
                    let kept = kept_rows.len();
                    rows = kept_rows;
                    Reading::Ranked { kept, of }
                }
                Some(Ok(Ranked::Thin { of, cut, rest })) => Reading::All(Some(format!(
                    "the embedding ranking was too thin to cut with: the weakest row it would \
                     have kept scored {cut:.2} against {rest:.2} for the {} it would have left \
                     behind, so every matched row was read.",
                    of - most
                ))),
                Some(Ok(Ranked::Few { of })) => Reading::All(Some(format!(
                    "the question ranked only {of} of the matched row(s) above zero, so there \
                     was no cut to make and every matched row was read."
                ))),
                Some(Err(why)) => Reading::All(Some(format!(
                    "the box's second similarity tier could not answer ({why}), so every matched \
                     row was read."
                ))),
            }
        };

        let chunks = chunk_rows(&rows, CHUNK);
        let total = chunks.len().min(MAX_CHUNKS);
        let covered: usize = chunks.iter().take(total).map(|c| c.rows).sum();
        let facts = Facts {
            session_id: hits.session_id.clone(),
            transcripts: hits.chain.len(),
            scanned: hits.scanned,
            matched: hits.matched,
            rows: rows.len(),
            covered,
            cut_at_ceiling: chunks.len() > total,
            forked: rows.iter().any(|r| r.generation > 0),
            reading,
        };

        let mut so_far = String::new();
        let mut cut_short_at = None;
        // A ctrl-o the table refused to hold the move with, said in the answer rather than
        // dropped: the fold ran here because there was nowhere to move it to.
        let mut move_refused: Option<String> = None;
        for (i, c) in chunks.iter().take(total).enumerate() {
            let n = i + 1;
            if ctx.cancelled() {
                return Invocation::interrupted(format!(
                    "the operator stopped this turn while `digest` was reading its rows{}. \
                     Nothing that was read was changed.",
                    match n > 1 {
                        true => format!(" ({} part(s) had been answered)", n - 1),
                        false => String::new(),
                    }
                ));
            }
            // The operator outranks the rest of the fold: a full fold is minutes and this call
            // is the only thing the session is doing, so a line typed now sits queued until it
            // ends. Stop, say where, and keep what the earlier parts established.
            if n > 1 && ctx.operator_waiting() {
                cut_short_at = Some(n - 1);
                break;
            }
            // A ctrl-o mid-fold (R449) is this call's too: the promote flag is taken here and
            // the parts not yet read move to a job of the session's table, so the turn goes on
            // and the answer arrives as that job's settlement. Only asked where a host exists,
            // since a handle with nowhere to live would settle nowhere - and the flag would
            // then be left for the next `bash` to take by mistake.
            if let Some(host) = ctx.backend.processes_arc()
                && let Some(identity) = ctx.backend.promote_requested()
            {
                let carry = Carry {
                    question: question.to_string(),
                    rest: chunks
                        .iter()
                        .take(total)
                        .skip(i)
                        .enumerate()
                        .map(|(j, c)| (n + j, c.clone()))
                        .collect(),
                    next: n,
                    total,
                    so_far: std::mem::take(&mut so_far),
                    facts: facts.clone(),
                };
                match self.moved_to_background(ctx, host, identity.clone(), carry) {
                    Ok(inv) => return inv,
                    Err(why) => move_refused = Some(why),
                }
            }
            // Liveness: a fold is minutes of work with nothing on the screen,
            // and the operator's rule from the oracle wait is that a pause nobody
            // announces reads as a hang.
            ctx.progress(format!(
                "digesting part {n} of {total} ({} rows, {} bytes)",
                c.rows,
                c.text.len()
            ));
            match self.runner.fold(question, &so_far, &c.text, n, total) {
                Ok(answer) => so_far = answer,
                Err(e) => {
                    // What was read is still worth having, and saying how far it got
                    // is the difference between a partial answer and a wrong one.
                    return Invocation::failed(
                        format!("the fold stopped at part {n} of {total}: {e}"),
                        if so_far.is_empty() {
                            "Nothing was read before it stopped, so there is no partial \
                             answer to report."
                                .to_string()
                        } else {
                            format!(
                                "What the first {} part(s) had established, which covers \
                                 the OLDEST rows and not the newest:\n\n{so_far}",
                                n - 1
                            )
                        },
                    );
                }
            }
        }

        if let Some(done) = cut_short_at {
            return Invocation::ok(format!(
                "{so_far}\n\n---\nSTOPPED EARLY at part {done} of {total}: the operator \
                 typed something while this was running, and it is theirs to answer \
                 first. What is above is what the OLDEST {done} part(s) established; \
                 the newest rows were not read. Read their message before deciding \
                 whether the rest of this is still worth doing — and if it is, call \
                 `digest` again.\n"
            ));
        }

        let mut out = final_answer(&so_far, total, &facts);
        if let Some(why) = move_refused {
            out.push_str(&format!(
                "\nThe ctrl-o move to the background was refused: {why}. The fold ran \
                 here instead, so it held the turn for its whole length.\n"
            ));
        }
        Invocation::ok(out)
    }
}

/// Bytes of the journal `job_output` reads. One line per part plus the answer, so this bounds
/// a pathological case (an answer past a megabyte) and not a size an ordinary one reaches.
const JOURNAL_BYTES: usize = 256 * 1024;

/// What a ctrl-o move carries out of the fold: the question, the parts not yet read, where the
/// fold stopped, and everything the settlement's answer is built from.
struct Carry {
    question: String,
    rest: Vec<(usize, Chunk)>,
    next: usize,
    total: usize,
    so_far: String,
    facts: Facts,
}

impl DigestTool {
    /// ctrl-o landed mid-fold (R449): the parts not yet read move to a job of this session's
    /// own table, the call answers `Backgrounded`, and the fold continues on the job's thread.
    /// The answer is the job's settlement, so it arrives when the work ends - the way a
    /// promoted command's output does. `Err` is the table refusing the handle, which the
    /// caller says in the answer and keeps folding with.
    fn moved_to_background(
        &self,
        ctx: &mut InvokeCtx<'_>,
        local: Arc<dyn ProcessHost>,
        identity: String,
        carry: Carry,
    ) -> Result<Invocation, String> {
        let Carry {
            question,
            rest,
            next,
            total,
            so_far,
            facts,
        } = carry;
        let handle = JobId::next();
        let job = Arc::new(DigestJob {
            slug: local.claim_name("digest"),
            started: Instant::now(),
            runner: Arc::clone(&self.runner),
            question,
            pending: Mutex::new(rest),
            so_far: Mutex::new(so_far),
            stopped: Mutex::new(None),
            total,
            facts,
            inner: Mutex::new(Inner::default()),
            settled: Condvar::new(),
            capture: Mutex::new(Capture::new(JOURNAL_BYTES)),
        });
        job.journal(&format!(
            "digest: moved to the background with part {next} of {total} still to read"
        ));
        if let Err(why) = local.hold(&handle, Arc::clone(&job) as Arc<dyn Aggregate>) {
            return Err(why.to_string());
        }
        // The call was blocked on this fold, so its answer is one the model is waiting for:
        // delivered the moment the last part settles, never held for a break.
        ctx.want_completion(&handle.0, WantedNow::Awaited);
        let name = format!("digest-{}", &handle.0[..handle.0.len().min(20)]);
        if std::thread::Builder::new()
            .name(name)
            .spawn({
                let me = Arc::clone(&job);
                move || me.track_loop()
            })
            .is_err()
        {
            // Nothing reads the remaining parts, and a handle that never settles is the silent
            // hang this shape exists to refuse: it settles as failed, and the call says why.
            job.settle(
                JobState::Exited { code: 1 },
                "its fold thread could not start, so the remaining parts were not read".into(),
            );
            return Err("the digest's fold thread could not start".to_string());
        }
        Ok(Invocation::backgrounded(
            handle.0.clone(),
            Duration::ZERO,
            letibot_transcript::Backgrounding::Operator { identity },
            format!(
                "`job_output` with job=\"{handle}\" reads the parts answered so far; \
                 `job_kill` ends the fold after the part being read."
            ),
            format!(
                "started `{}`: the digest moved to the background with part {next} of \
                 {total} still to read.\n\n{}\n",
                crate::exec::job_label(Some(&job.slug), &handle.0),
                super::DELIVERED,
            ),
        ))
    }
}

/// One backgrounded digest, as the session's job table holds it (R449): the parts not yet read,
/// the answer so far, and the thread that keeps folding. `state` is the truth once it is not
/// `Running`, and `output` is an append-only journal, so an offset stays meaningful.
struct DigestJob {
    /// The name it answers to - `digest`, `digest-2`, … claimed out of the host's own record.
    slug: String,
    started: Instant,
    runner: Arc<dyn DigestRunner>,
    question: String,
    /// The parts not yet folded, each with the part number it carries, in order.
    pending: Mutex<Vec<(usize, Chunk)>>,
    so_far: Mutex<String>,
    /// Who ended it, when somebody did - `None` until a kill.
    stopped: Mutex<Option<String>>,
    total: usize,
    facts: Facts,
    inner: Mutex<Inner>,
    /// Rung when the fold ends - what [`Aggregate::wait`] blocks on.
    settled: Condvar,
    /// The journal `job_output` reads.
    capture: Mutex<Capture>,
}

/// What the fold thread and every reader share.
#[derive(Default)]
struct Inner {
    state: Option<JobState>,
    took: Option<Duration>,
    report: String,
}

impl DigestJob {
    fn journal(&self, line: &str) {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("{line}\n").as_bytes());
    }

    /// The ending, once: the state, the time, and the report the settlement carries.
    fn settle(&self, state: JobState, report: String) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.state.is_some() {
                return;
            }
            g.took = Some(self.started.elapsed());
            g.state = Some(state);
            g.report = report.clone();
        }
        self.journal(&report);
        self.settled.notify_all();
    }

    /// The fold on this job's own thread: the remaining parts in order, the journal saying which
    /// part is being read, and the answer settled when the last one is. A kill ends it at the
    /// next boundary - a part being read is a read-only child, and [`DigestRunner`] has no door
    /// to one, so the ending is said and it comes.
    fn track_loop(&self) {
        let mut so_far = self
            .so_far
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut done = 0usize;
        loop {
            if let Some(by) = self
                .stopped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                let known = if so_far.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n\nWhat the first {done} part(s) had established, which covers \
                         the OLDEST rows and not the newest:\n\n{so_far}"
                    )
                };
                self.settle(
                    JobState::Killed { by: by.clone() },
                    format!(
                        "the digest was ended by {by} after part {done} of {}.{}",
                        self.total, known
                    ),
                );
                return;
            }
            let next = {
                let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                if g.is_empty() {
                    None
                } else {
                    Some(g.remove(0))
                }
            };
            let Some((n, chunk)) = next else {
                self.settle(
                    JobState::Exited { code: 0 },
                    final_answer(&so_far, self.total, &self.facts),
                );
                return;
            };
            self.journal(&format!(
                "digesting part {n} of {} ({} rows)",
                self.total, chunk.rows
            ));
            match self
                .runner
                .fold(&self.question, &so_far, &chunk.text, n, self.total)
            {
                Ok(answer) => {
                    so_far = answer;
                    done = n;
                }
                Err(why) => {
                    // What was read is still worth having, and saying how far it got is the
                    // difference between a partial answer and a wrong one - the foreground
                    // failure's own words, settled instead of returned.
                    let partial = if so_far.is_empty() {
                        "Nothing was read before it stopped, so there is no partial answer \
                         to report."
                            .to_string()
                    } else {
                        format!(
                            "What the first {done} part(s) had established, which covers \
                             the OLDEST rows and not the newest:\n\n{so_far}"
                        )
                    };
                    self.settle(
                        JobState::Exited { code: 1 },
                        format!(
                            "the fold stopped at part {n} of {}: {why}\n\n{partial}",
                            self.total
                        ),
                    );
                    return;
                }
            }
        }
    }
}

impl Aggregate for DigestJob {
    fn command(&self) -> String {
        // There is no single command line here, and the parts are what this job is: the fold
        // of one session's findings, however many parts it takes.
        format!(
            "digest: fold of session {} ({} part(s))",
            self.facts.session_id, self.total
        )
    }

    fn slug(&self) -> Option<String> {
        Some(self.slug.clone())
    }

    fn state(&self) -> JobState {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            .clone()
            .unwrap_or(JobState::Running)
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn ran_for(&self) -> Option<Duration> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).took
    }

    fn produced(&self) -> u64 {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .produced()
    }

    fn since_last_output(&self) -> Option<Duration> {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .since_last()
    }

    fn output(&self, from: u64, limit: usize) -> OutputSlice {
        self.capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slice(from, limit)
    }

    fn wait(&self, within: Duration) -> Option<JobState> {
        let began = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(state) = &g.state {
                return Some(state.clone());
            }
            let left = within.saturating_sub(began.elapsed());
            if left.is_zero() {
                return None;
            }
            let (held, _) = self
                .settled
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            g = held;
        }
    }

    fn kill(&self, by: &str) -> Vec<Reaped> {
        {
            let mut g = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_none() {
                *g = Some(by.to_string());
            }
        }
        // No pids to reap: the parts are subagents, not processes of this host, and the fold
        // thread ends at its next boundary. The row says the ending is coming, not that it has
        // landed - `state` stays `Running` until it does.
        self.journal(&format!(
            "stopped by {by} - the fold ends after the part being read"
        ));
        Vec::new()
    }

    fn report(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .report
            .clone()
    }
}

/// One chunk of rows, rendered for a prompt.
#[derive(Clone)]
struct Chunk {
    text: String,
    rows: usize,
}

/// How many rows a ranked read keeps: `top` when the caller gave one, clamped to the range a
/// question about a sweep is answered from. Below it the read is a sample of the sweep, above it
/// the one pass becomes the fold by another name.
const TOP_DEFAULT: usize = 40;
const TOP_MIN: usize = 30;
const TOP_MAX: usize = 50;

/// How far above the rows under the cut the weakest kept row must sit for the cut to be trusted:
/// one standard deviation, and at least this much of the score in absolute terms. Both are needed,
/// because a compressed embedding gives a tiny deviation to everything - the z alone would call a
/// rounding difference a separation, and the lift alone would call a wide corpus a ranking.
const SEPARATED_Z: f64 = 1.0;
const SEPARATED_LIFT: f64 = 0.01;
/// A deviation this small is a corpus of identical scores, not a distribution to measure.
const SEPARATED_SD: f64 = 1e-6;

/// What the ranking did with the matched rows.
enum Ranked {
    /// The question ranked the rows and these are the ones to read, oldest first.
    Kept(Vec<super::transcript::TranscriptRow>),
    /// The cut sat in the body of the scores: read every matched row instead.
    Thin { of: usize, cut: f64, rest: f64 },
    /// Fewer rows scored above zero than the cut holds, so there is no ranking to cut with.
    Few { of: usize },
}

/// Ask the question of every matched row through the box's second tier - the same `Corpus` and
/// `Tier` a note or a skill is scored through - and keep the best `most` when the cut is separated
/// from the rows it leaves behind.
///
/// The rows are embedded on their first [`bounded`] characters: the model reads at most that much
/// and drops the rest, so a 40 KB tool result costs the same as its opening. Nothing here is
/// lexical-only: `Corpus` blends the words with the meaning, and the call's own `match` usually
/// weighs nothing by then (a term in every row has no idf), which leaves the meaning to rank.
fn rank_rows(
    rows: &[super::transcript::TranscriptRow],
    question: &str,
    tier: &Tier,
    most: usize,
) -> Result<Ranked, TierError> {
    // Keyed by the row's place in `rows`, because that is how the corpus hands a score back.
    let docs: Vec<(std::path::PathBuf, String)> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            (
                std::path::PathBuf::from(i.to_string()),
                bounded(&r.text).to_string(),
            )
        })
        .collect();
    let corpus = Corpus::of_texts(&docs);
    corpus.fill(Some(tier))?;
    let mut scores = vec![0.0f64; rows.len()];
    let mut order: Vec<usize> = Vec::with_capacity(rows.len());
    for (key, score) in corpus.ranked_with(question, rows.len(), Some(tier)) {
        if let Ok(i) = key.to_string_lossy().parse::<usize>() {
            scores[i] = score;
            order.push(i);
        }
    }
    if order.len() <= most {
        return Ok(Ranked::Few { of: order.len() });
    }
    let cut = scores[order[most - 1]];
    let mut kept: Vec<bool> = vec![false; rows.len()];
    for &i in order.iter().take(most) {
        kept[i] = true;
    }
    let rest: Vec<f64> = (0..rows.len())
        .filter(|i| !kept[*i])
        .map(|i| scores[i])
        .collect();
    let mean = rest.iter().sum::<f64>() / rest.len() as f64;
    let sd = (rest.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / rest.len() as f64).sqrt();
    let lift = cut - mean;
    if lift < SEPARATED_LIFT || (sd > SEPARATED_SD && lift / sd < SEPARATED_Z) {
        return Ok(Ranked::Thin {
            of: rows.len(),
            cut,
            rest: mean,
        });
    }
    let mut picked: Vec<super::transcript::TranscriptRow> =
        order.iter().take(most).map(|&i| rows[i].clone()).collect();
    // The fold is cumulative and oldest-first whatever picked the rows: the parts are read in the
    // order they were said, not in the order they scored.
    picked.sort_by_key(|r| (std::cmp::Reverse(r.generation), r.seq));
    Ok(Ranked::Kept(picked))
}

/// How many rows a ranked read keeps, from the call's own `top`.
fn keep_top(args: &Value) -> usize {
    args.get("top")
        .and_then(|v| v.as_u64())
        .map(|v| usize::try_from(v).unwrap_or(TOP_MAX))
        .map(|v| v.clamp(TOP_MIN, TOP_MAX))
        .unwrap_or(TOP_DEFAULT)
}

/// What the answer's footer says: what was read, from how many transcripts, and what was cut.
/// Built once per call and carried by a promoted fold too, so the settlement a job delivers
/// cannot drift from the shape the foreground answer has.
#[derive(Clone)]
struct Facts {
    session_id: String,
    transcripts: usize,
    scanned: usize,
    matched: usize,
    rows: usize,
    covered: usize,
    /// Some of the matched rows were NOT read: the newest ones, past the part ceiling.
    cut_at_ceiling: bool,
    /// The search walked transcripts this conversation forked away from.
    forked: bool,
    /// How the rows that were read were picked: the ranked read's counts, or why every matched
    /// row was read instead.
    reading: Reading,
}

/// How the read was chosen, for the footer: the ranked read's two counts, or the sentence that
/// says why every matched row was read - `None` where there is nothing to explain.
#[derive(Clone)]
enum Reading {
    /// The question ranked the rows and `kept` of `of` matched rows were read.
    Ranked { kept: usize, of: usize },
    /// Every matched row was read.
    All(Option<String>),
}

/// The answer's body and footer, one function for the call that finished in the foreground and
/// the one a promote moved to a job, so the two cannot say different things about the same fold.
fn final_answer(so_far: &str, total: usize, facts: &Facts) -> String {
    let mut out = format!(
        "{so_far}\n\n---\nRead by a subagent over {} row(s) of session {}, in {total} part(s), \
         across {} transcript(s){}. {} row(s) were searched.\n",
        facts.covered,
        facts.session_id,
        facts.transcripts,
        if facts.forked {
            " — including transcripts this conversation forked away from, which are \
             not in your context"
        } else {
            ""
        },
        facts.scanned,
    );
    if facts.cut_at_ceiling {
        out.push_str(&format!(
            "\nNOT EVERYTHING: {} of {} matched rows were read. The rest are the \
             NEWEST ones, cut at the {MAX_CHUNKS}-part ceiling. Narrow with `match` \
             or `last` and ask again — this answer is about the older end of the \
             conversation.\n",
            facts.covered, facts.rows,
        ));
    }
    // How the rows were picked (R459): a ranked read says what it left behind, and a whole read
    // says why it was whole.
    match &facts.reading {
        Reading::Ranked { kept, of } => out.push_str(&format!(
            "\nThe question was ranked against all {of} row(s) through this box's embedding \
             tier, and the {kept} most alike were read; the other {} scored lower and were not \
             read. `all: true` reads every matched row instead.\n",
            of - kept
        )),
        Reading::All(Some(why)) => out.push_str(&format!("\n{why}\n")),
        Reading::All(None) => {}
    }
    // The pull ceiling is the SEARCH's, not the read's: on a ranked read {rows} is the cut, and
    // saying the ceiling pulled it would blame the wrong limit.
    if facts.matched > facts.rows && !matches!(facts.reading, Reading::Ranked { .. }) {
        out.push_str(&format!(
            "\n{} rows matched but only {} were pulled ({MAX_ROWS} is the ceiling), \
             so this is not the whole of what matched.\n",
            facts.matched, facts.rows
        ));
    }
    out
}

/// Pack rows into chunks at a byte budget, never splitting a row across two: a row cut in half
/// is read as two rows, and a tool result whose first half says `ok` and second says `failed` is
/// exactly the row that gets cut. A row over the budget gets a chunk of its own, not dropped.
fn chunk_rows(rows: &[super::transcript::TranscriptRow], cap: usize) -> Vec<Chunk> {
    let mut out: Vec<Chunk> = Vec::new();
    let mut cur = String::new();
    let mut n = 0usize;
    for r in rows {
        let piece = format!(
            "[gen {} seq {} {}{}]\n{}\n\n",
            r.generation,
            r.seq,
            r.kind,
            if r.tool.is_empty() {
                String::new()
            } else {
                format!(" {}", r.tool)
            },
            r.text.trim()
        );
        if !cur.is_empty() && cur.len() + piece.len() > cap {
            out.push(Chunk {
                text: std::mem::take(&mut cur),
                rows: n,
            });
            n = 0;
        }
        cur.push_str(&piece);
        n += 1;
    }
    if !cur.is_empty() {
        out.push(Chunk { text: cur, rows: n });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::transcript::{ChainLink, SessionRow, TranscriptHits, TranscriptRow};
    use std::sync::Mutex;

    struct Rows(Vec<TranscriptRow>);

    impl TranscriptSource for Rows {
        fn sessions(&self) -> Vec<SessionRow> {
            Vec::new()
        }
        fn find(&self, q: &TranscriptQuery) -> Result<TranscriptHits, String> {
            let rows: Vec<TranscriptRow> = self
                .0
                .iter()
                .filter(|r| match &q.matching {
                    None => true,
                    Some(m) => r.text.to_lowercase().contains(&m.to_lowercase()),
                })
                .cloned()
                .collect();
            Ok(TranscriptHits {
                matched: rows.len(),
                scanned: self.0.len(),
                session_id: "s1".into(),
                session_title: String::new(),
                chain: vec![ChainLink {
                    transcript_id: "s1#t0".into(),
                    generation: 0,
                    rows: self.0.len() as u32,
                    forked_at_seq: None,
                }],
                rows,
            })
        }
    }

    /// Records every fold it is asked for, so a test can assert on the ORDER and on
    /// what each part was handed.
    #[derive(Default)]
    struct Recorder {
        seen: Mutex<Vec<(String, String, usize, usize)>>,
    }

    impl DigestRunner for Recorder {
        fn fold(
            &self,
            question: &str,
            so_far: &str,
            chunk: &str,
            n: usize,
            of: usize,
        ) -> Result<String, String> {
            self.seen
                .lock()
                .unwrap()
                .push((so_far.to_string(), chunk.to_string(), n, of));
            Ok(format!("after part {n}: {question}"))
        }
    }

    struct Boom;
    impl DigestRunner for Boom {
        fn fold(&self, _: &str, _: &str, _: &str, n: usize, _: usize) -> Result<String, String> {
            if n == 1 {
                Ok("part one said something".into())
            } else {
                Err("the child died".into())
            }
        }
    }

    /// A runner that presses ctrl-o while part 1 is being read: the flag lands after the first
    /// fold, so the move carries part 2 on and not part 1 - the mid-fold shape R449 is about.
    struct PromoteMidFold {
        promote: Arc<Mutex<Option<String>>>,
        folds: Mutex<usize>,
    }

    impl DigestRunner for PromoteMidFold {
        fn fold(&self, _: &str, _: &str, _: &str, n: usize, _: usize) -> Result<String, String> {
            let mut g = self.folds.lock().unwrap_or_else(|e| e.into_inner());
            *g += 1;
            if *g == 1 {
                *self.promote.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some("dead@lab2x1".into());
            }
            Ok(format!("after part {n}"))
        }
    }

    fn row(generation: u32, seq: u32, text: &str) -> TranscriptRow {
        TranscriptRow {
            transcript_id: format!("s1#t{generation}"),
            seq,
            kind: "user".into(),
            tool: String::new(),
            text: text.into(),
            created_ms: 0,
            generation,
        }
    }

    fn ask(
        rows: Vec<TranscriptRow>,
        runner: Arc<dyn DigestRunner>,
        args: Value,
    ) -> crate::ToolResult {
        ask_with(rows, runner, args, None)
    }

    fn ask_with(
        rows: Vec<TranscriptRow>,
        runner: Arc<dyn DigestRunner>,
        args: Value,
        waiting: Option<crate::runtime::OperatorWaiting>,
    ) -> crate::ToolResult {
        ask_ranked(rows, runner, args, waiting, None)
    }

    /// [`ask_with`] with the box's second tier attached - which is what makes a read ranked, and
    /// `None` which is what every other test in this file wants.
    fn ask_ranked(
        rows: Vec<TranscriptRow>,
        runner: Arc<dyn DigestRunner>,
        args: Value,
        waiting: Option<crate::runtime::OperatorWaiting>,
        tier: Option<Tier>,
    ) -> crate::ToolResult {
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(
            DigestTool::new(Arc::new(Rows(rows)), runner).with_tier(tier),
        ))
        .unwrap();
        let d = crate::backend::tempdir::TempDir::new();
        let b = crate::backend::HostBackend::new(d.path()).unwrap();
        let mut rt = crate::runtime::ToolRuntime::new(reg, Box::new(b));
        if let Some(w) = waiting {
            rt = rt.with_operator_waiting(w);
        }
        rt.invoke(
            "t",
            &letibot_transcript::ToolCall {
                id: "c".into(),
                name: "digest".into(),
                arguments: args.to_string(),
            },
            &mut crate::NullToolSink,
        )
    }

    /// A fold stops when the operator speaks, and says where it stopped. The fixture answers "yes"
    /// from the second part on (a cut at part zero returns nothing and looks like a failure), and
    /// asserts the fold ran more than once, did not run them all, and says so.
    #[test]
    fn a_fold_stops_when_the_operator_is_waiting() {
        let rows: Vec<TranscriptRow> = (0..40)
            .map(|i| row(0, i, &format!("row {i}: {}", "x".repeat(2_000))))
            .collect();
        let rec: Arc<Recorder> = Arc::new(Recorder::default());

        // How many parts it WOULD have folded, uninterrupted. Without this the
        // "stopped early" assertion below has nothing to be early against.
        let all: Arc<Recorder> = Arc::new(Recorder::default());
        let _ = ask(
            rows.clone(),
            all.clone(),
            serde_json::json!({"question": "what happened"}),
        );
        let total = all.seen.lock().unwrap().len();
        assert!(
            total > 2,
            "the fixture must fold several parts, got {total}"
        );

        let waiting = std::sync::Arc::new(|| true) as crate::runtime::OperatorWaiting;
        let r = ask_with(
            rows,
            rec.clone(),
            serde_json::json!({"question": "what happened"}),
            Some(waiting),
        );
        let folded = rec.seen.lock().unwrap().len();
        assert_eq!(
            folded, 1,
            "the first part always runs — a cut before it would report nothing"
        );
        assert!(folded < total, "it stopped early: {folded} of {total}");
        assert!(
            r.payload.contains("STOPPED EARLY at part 1"),
            "and it says where: {}",
            r.payload
        );
        assert!(
            r.payload.contains("after part 1"),
            "what the first part established is still reported: {}",
            r.payload
        );
        assert!(
            !r.payload.contains("Read by a subagent over 40 row(s)"),
            "it must not also claim it read them all: {}",
            r.payload
        );
    }

    /// A ctrl-o mid-fold (R449): the promote flag is THIS call's too. The parts not yet read
    /// move to a job of the session's table, the call answers `Backgrounded` with the operator
    /// named, the flag is taken (not left for the next `bash`), the completion is wanted the
    /// moment it exists, and the remaining parts fold on the job's own thread - the answer
    /// settles as the job's report, the way a promoted command's output arrives.
    #[test]
    fn a_promote_mid_fold_moves_the_remaining_parts_to_a_job() {
        use crate::exec::{JobId, JobState, ProcessHost as _};
        let rows: Vec<TranscriptRow> = (0..40)
            .map(|i| row(0, i, &format!("row {i}: {}", "x".repeat(2_000))))
            .collect();
        let promote: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let runner: Arc<dyn DigestRunner> = Arc::new(PromoteMidFold {
            promote: Arc::clone(&promote),
            folds: Mutex::new(0),
        });
        // A host that starts nothing: a digest job of jobs holds no process of this box, only
        // the remaining parts - the same shape the jobwatch's own job-of-jobs test holds.
        let d = crate::backend::tempdir::TempDir::new();
        let host = Arc::new(crate::exec::HostProcesses::with_tree(
            d.path(),
            Box::new(crate::exec::NoScopes::new(
                "a digest job of jobs holds no process of this box",
            )),
        ));
        let backend = crate::backend::HostBackend::executable_with(d.path(), Arc::clone(&host))
            .expect("fixture root")
            .with_promote_channel(Arc::clone(&promote));
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(DigestTool::new(Arc::new(Rows(rows)), runner)))
            .unwrap();
        let wanted: Arc<Mutex<Vec<(String, crate::runtime::WantedNow)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let rt = crate::runtime::ToolRuntime::new(reg, Box::new(backend)).with_completion_wanted(
            Arc::new({
                let w = Arc::clone(&wanted);
                move |job: &str, why: crate::runtime::WantedNow| {
                    w.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((job.to_string(), why))
                }
            }),
        );
        let r = rt.invoke(
            "t",
            &letibot_transcript::ToolCall {
                id: "c".into(),
                name: "digest".into(),
                arguments: serde_json::json!({"question": "what happened"}).to_string(),
            },
            &mut crate::NullToolSink,
        );
        let (handle, how) = match &r.outcome {
            letibot_transcript::ToolOutcome::Backgrounded { handle, how, .. } => {
                (handle.clone(), how.clone())
            }
            other => panic!("{:?}: {}", other, r.payload),
        };
        assert_eq!(
            how,
            letibot_transcript::Backgrounding::Operator {
                identity: "dead@lab2x1".into()
            },
            "the move is attributed to the head that asked"
        );
        // Part 1 was folded here and the rest moved: the payload says where it picked up.
        assert!(
            r.payload.contains("moved to the background with part 2 of"),
            "{}",
            r.payload
        );
        // The flag was TAKEN, not left for the next `bash` call to act on by mistake.
        assert!(
            promote.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
            "the promote flag must not outlive the move that took it"
        );
        // The completion is wanted the moment the last part settles: the call was blocked on
        // this fold, so its answer is delivered, never held for a break.
        let wanted = wanted.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            wanted
                .iter()
                .any(|(j, w)| j == &handle && *w == crate::runtime::WantedNow::Awaited),
            "the settlement is wanted now: {wanted:?}"
        );
        drop(wanted);
        // The job is in the table, and the fold settles as its report: the whole answer, the
        // shape the foreground call would have returned.
        let jid = JobId(handle.clone());
        let mut state = None;
        for _ in 0..500 {
            let view = host.job(&jid).expect("the handle is in the table");
            if !view.state.is_running() {
                state = Some(view.state);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            state,
            Some(JobState::Exited { code: 0 }),
            "the fold runs to its end on the job's thread"
        );
        let report = host
            .settlement_note(&jid)
            .expect("the settlement carries the answer");
        assert!(
            report.contains("after part 4"),
            "the last part's answer is the report: {report}"
        );
        assert!(
            report.contains("Read by a subagent over 40 row(s)"),
            "the footer is the foreground answer's own: {report}"
        );
    }

    /// The whole point: many rows go out, one answer comes back, and the rows are
    /// not in it.
    #[test]
    fn the_rows_go_to_the_subagent_and_only_the_answer_comes_back() {
        let rows: Vec<TranscriptRow> = (0..40)
            .map(|i| row(0, i, &format!("row {i}: {}", "x".repeat(2_000))))
            .collect();
        let rec: Arc<Recorder> = Arc::new(Recorder::default());
        let r = ask(
            rows,
            rec.clone(),
            serde_json::json!({"question": "what happened"}),
        );
        // More than one part, because 40 * 2k is past the chunk budget.
        let seen = rec.seen.lock().unwrap();
        assert!(seen.len() > 1, "it folded in {} part(s)", seen.len());
        // The answer is the LAST fold's, and the bulk never reached this context.
        assert!(r.payload.contains("what happened"), "{}", r.payload);
        assert!(
            !r.payload.contains(&"x".repeat(2_000)),
            "the rows did not come back: {} bytes",
            r.payload.len()
        );
        assert!(
            r.payload.contains("Read by a subagent over 40 row(s)"),
            "{}",
            r.payload
        );
    }

    /// The fold is cumulative and oldest-first: part 2 is handed part 1's answer,
    /// and generation 1 (older) is read before generation 0.
    #[test]
    fn the_fold_carries_what_is_known_and_reads_oldest_first() {
        let rows = vec![
            row(0, 0, &format!("the newer one {}", "n".repeat(20_000))),
            row(1, 9, &format!("the older one {}", "o".repeat(20_000))),
        ];
        let rec: Arc<Recorder> = Arc::new(Recorder::default());
        ask(rows, rec.clone(), serde_json::json!({"question": "q"}));
        let seen = rec.seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "two chunks");
        assert!(seen[0].1.contains("the older one"), "gen 1 is read first");
        assert!(seen[1].1.contains("the newer one"), "gen 0 second");
        assert!(seen[0].0.is_empty(), "the first fold knows nothing yet");
        assert_eq!(
            seen[1].0, "after part 1: q",
            "the second is handed the first"
        );
    }

    /// A fold that dies mid-way reports how far it got and what it had - a partial
    /// answer labelled as partial, not a whole one that is quietly missing the end.
    #[test]
    fn a_dead_subagent_returns_what_was_read_and_says_it_is_the_old_end() {
        let rows = vec![
            row(0, 0, &"a".repeat(20_000)),
            row(0, 1, &"b".repeat(20_000)),
        ];
        let r = ask(rows, Arc::new(Boom), serde_json::json!({"question": "q"}));
        assert!(
            matches!(&r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
            "{:?}",
            r.outcome
        );
        assert!(
            r.payload.contains("part one said something"),
            "{}",
            r.payload
        );
        assert!(r.payload.contains("OLDEST"), "{}", r.payload);
    }

    /// No question is a refusal, not a summary of everything.
    #[test]
    fn a_digest_without_a_question_refuses() {
        let r = ask(
            vec![row(0, 0, "x")],
            Arc::new(NoDigest),
            serde_json::json!({}),
        );
        assert!(matches!(
            &r.outcome,
            letibot_transcript::ToolOutcome::Failed { .. }
        ));
        assert!(r.payload.contains("nothing to read FOR"), "{}", r.payload);
    }

    /// Nothing matched: no subagent is started, and the caller is sent to
    /// `transcript` for the miss report rather than given an empty summary.
    #[test]
    fn a_miss_starts_no_subagent() {
        let r = ask(
            vec![row(0, 0, "something else")],
            Arc::new(NoDigest),
            serde_json::json!({"question": "q", "match": "absent"}),
        );
        assert!(r.payload.contains("nothing to digest"), "{}", r.payload);
        assert!(r.payload.contains("no subagent was"), "{}", r.payload);
    }

    /// A row larger than the chunk budget gets its own chunk rather than being
    /// split - a tool result cut in half reads as two results.
    #[test]
    fn an_oversized_row_is_never_split() {
        let rows = vec![row(0, 0, &"z".repeat(50_000)), row(0, 1, "small")];
        let chunks = chunk_rows(&rows, CHUNK);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].rows, 1);
        assert!(
            chunks[0].text.contains(&"z".repeat(50_000)),
            "whole, not halved"
        );
    }

    #[test]
    fn no_runner_refuses_by_name_rather_than_answering_here() {
        let r = ask(
            vec![row(0, 0, "x")],
            Arc::new(NoDigest),
            serde_json::json!({"question": "q"}),
        );
        let said = match &r.outcome {
            letibot_transcript::ToolOutcome::Failed { reason } => format!("{reason} {}", r.payload),
            _ => r.payload.clone(),
        };
        assert!(
            said.contains("nobody to read"),
            "the refusal names what is missing: {said}"
        );
        // And it does not price the door it offers: *"it costs this context the
        // rows"* was the model being told to size its work by its own context.
        for priced in ["costs this context", "costs you"] {
            assert!(
                !said.contains(priced),
                "no context arithmetic — `{priced}` is in: {said}"
            );
        }
        assert!(
            said.contains("`transcript` with a `limit`"),
            "and it still names the door that works: {said}"
        );
    }

    /// A part reader is the tool's helper, named for its part, and its answer is marked read where
    /// the tool reads it: readers without either were announced to the model as subagents it had
    /// started, all called `you-are-reading-part`.
    #[test]
    fn a_part_reader_is_a_named_helper_whose_answer_is_marked_read() {
        #[derive(Default)]
        struct Fake {
            started: Mutex<Vec<TaskSpec>>,
            consumed: Mutex<Vec<String>>,
        }
        impl TaskRunner for Fake {
            fn start(&self, _prompt: &str, spec: &TaskSpec) -> Result<String, String> {
                let mut s = self.started.lock().unwrap();
                s.push(spec.clone());
                Ok(format!("s-1-sub-{}", s.len()))
            }
            fn collect(&self, handle: &str, _t: std::time::Duration) -> TaskStatus {
                if handle.ends_with("-2") {
                    TaskStatus::Running {
                        note: None,
                        child: None,
                    }
                } else {
                    TaskStatus::Done {
                        answer: "read".into(),
                        child: None,
                    }
                }
            }
            fn consumed(&self, handle: &str) {
                self.consumed.lock().unwrap().push(handle.to_string());
            }
        }
        let fake = Arc::new(Fake::default());
        let digest = SubagentDigest::new(fake.clone());
        assert_eq!(digest.fold("q", "", "rows", 1, 12).unwrap(), "read");
        // A part still running when the fold gives up has not been read, and is not marked.
        assert!(digest.fold("q", "read", "rows", 2, 12).is_err());
        let started = fake.started.lock().unwrap();
        assert!(started.iter().all(|s| s.helper), "{started:?}");
        assert_eq!(started[0].slug.as_deref(), Some("read-part-1-of-12"));
        assert_eq!(started[1].slug.as_deref(), Some("read-part-2-of-12"));
        assert_eq!(
            *fake.consumed.lock().unwrap(),
            vec!["s-1-sub-1".to_string()]
        );
    }

    /// A reader's brief is known by its words, so a record from before helpers were marked
    /// is still known for one - and the words are the ones `fold` writes.
    #[test]
    fn a_part_readers_brief_is_known_by_its_words() {
        #[derive(Default)]
        struct Briefs(Mutex<Vec<String>>);
        impl TaskRunner for Briefs {
            fn start(&self, prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
                self.0.lock().unwrap().push(prompt.to_string());
                Ok("s-1-sub-1".into())
            }
            fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
                TaskStatus::Done {
                    answer: "a".into(),
                    child: None,
                }
            }
        }
        let b = Arc::new(Briefs::default());
        SubagentDigest::new(b.clone())
            .fold("why", "", "rows", 3, 12)
            .unwrap();
        let brief = b.0.lock().unwrap()[0].clone();
        assert!(is_part_reader_brief(&brief), "{brief}");
        // pg-noop's records, verbatim openings.
        assert!(is_part_reader_brief(
            "You are reading part 1 of 12 of a longer body of text on somebody else's behalf. \
             They asked:\n\n  (1) what did it measure"
        ));
        for not in [
            "You are reading part of the design doc; fix the parser",
            "Fix the thing. You are reading part 1 of 12 of a longer body of text on somebody \
             else's behalf.",
            "",
        ] {
            assert!(!is_part_reader_brief(not), "{not}");
        }
    }

    /// A runner that refuses what the seat may not start, as the daemon's spawn does.
    struct Seated {
        reach: super::super::task::TaskReach,
        started: Mutex<Vec<TaskSpec>>,
    }

    impl Seated {
        fn new(roles: &[&str]) -> Arc<Seated> {
            let offers = roles
                .iter()
                .map(|r| super::super::task::RoleOffer {
                    name: r.to_string(),
                    purpose: String::new(),
                })
                .collect();
            Arc::new(Seated {
                reach: super::super::task::TaskReach::anywhere().with_roles(offers),
                started: Mutex::new(Vec::new()),
            })
        }
    }

    impl TaskRunner for Seated {
        fn start(&self, _prompt: &str, spec: &TaskSpec) -> Result<String, String> {
            self.reach.may_start(&spec.role)?;
            let mut s = self.started.lock().unwrap();
            s.push(spec.clone());
            Ok(format!("s-1-sub-{}", s.len()))
        }
        fn collect(&self, _h: &str, _t: std::time::Duration) -> TaskStatus {
            TaskStatus::Done {
                answer: "read".into(),
                child: None,
            }
        }
    }

    fn profiles(names: &[&str]) -> StartableRoles {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        Arc::new(move || {
            let table = crate::profiles::Profiles::builtins();
            names
                .iter()
                .filter_map(|n| table.find(n).ok().flatten())
                .collect()
        })
    }

    fn digest_on(roles: &[&str]) -> (Arc<Seated>, crate::ToolResult) {
        let seat = Seated::new(roles);
        let runner = Arc::new(SubagentDigest::new(seat.clone()).with_roles(profiles(roles)));
        let rows: Vec<TranscriptRow> = (0..40)
            .map(|i| row(0, i, &format!("row {i}: {}", "x".repeat(2_000))))
            .collect();
        let r = ask(rows, runner, serde_json::json!({"question": "q"}));
        (seat, r)
    }

    /// A seat without `researcher` (the default list) digests through `explore`, every part read.
    #[test]
    fn a_seat_without_researcher_reads_every_part_through_explore() {
        let (seat, r) = digest_on(&["coder", "explore", "reviewer"]);
        assert!(
            r.payload.contains("Read by a subagent over 40 row(s)"),
            "{:?} {}",
            r.outcome,
            r.payload
        );
        let started = seat.started.lock().unwrap();
        assert!(started.len() > 1, "{} part(s)", started.len());
        for s in started.iter() {
            assert_eq!(s.role, "explore");
            assert!(s.helper);
            assert!(s.downgrade.deny.contains(&crate::schema::Access::Write));
        }
    }

    #[test]
    fn a_seat_with_researcher_still_reads_through_researcher() {
        let (seat, _) = digest_on(&["coder", "explore", "researcher"]);
        let started = seat.started.lock().unwrap();
        assert!(!started.is_empty());
        assert!(
            started.iter().all(|s| s.role == "researcher"),
            "{started:?}"
        );
    }

    /// Without `researcher` or `explore`, the narrowest no-write role; never `coder`.
    #[test]
    fn the_reader_is_the_narrowest_read_only_role_and_never_coder() {
        let table = crate::profiles::Profiles::builtins();
        let pick = |names: &[&str]| {
            let rows: Vec<_> = names
                .iter()
                .filter_map(|n| table.find(n).ok().flatten())
                .collect();
            part_reader_role(&rows)
        };
        assert_eq!(pick(&["coder", "reviewer"]).unwrap(), "reviewer");
        assert!(pick(&["coder"]).is_err());
        assert!(pick(&[]).is_err());
    }

    /// No read-only role: refused before the rows are split, nothing started.
    #[test]
    fn a_seat_with_no_read_only_role_refuses_before_splitting() {
        let (seat, r) = digest_on(&["coder"]);
        assert!(
            matches!(&r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
            "{:?}",
            r.outcome
        );
        assert!(seat.started.lock().unwrap().is_empty());
        let said = match &r.outcome {
            letibot_transcript::ToolOutcome::Failed { reason } => format!("{reason} {}", r.payload),
            _ => r.payload.clone(),
        };
        assert!(said.contains("no read-only role"), "{said}");
    }

    // ---- the ranked read (R459) ----

    /// The box's second tier as a fixture: one dimension per word group, so a row carrying the
    /// question's word scores 1.0 against it and a row carrying only the other group scores 0.
    /// The directory is returned because the cache lives in it.
    fn planted(groups: &[&[&str]]) -> (crate::backend::tempdir::TempDir, Tier) {
        let d = crate::backend::tempdir::TempDir::new();
        let t = letibot_embeddings::testing::planted(d.path(), groups);
        (d, t)
    }

    /// A hundred matched rows of which 45 are about the question's subject: a sweep where the
    /// ranking has something to leave behind. `bytes` pads each row to the size of a finding.
    fn a_sweep(bytes: usize) -> Vec<TranscriptRow> {
        (0..100)
            .map(|i| {
                if i % 20 < 9 {
                    row(
                        0,
                        i,
                        &format!(
                            "row {i}: the compaction dropped the summary {}",
                            "x".repeat(bytes)
                        ),
                    )
                } else {
                    row(
                        0,
                        i,
                        &format!(
                            "row {i}: cargo printed no Checking line for the crate {}",
                            "c".repeat(bytes)
                        ),
                    )
                }
            })
            .collect()
    }

    fn about_compaction() -> Value {
        serde_json::json!({"question": "why did the compaction drop the summary?"})
    }

    /// How many of the folded chunks carried a word - the count of rows actually READ, which is
    /// what a ranked read promises to bound and a fold does not.
    fn folded_with(rec: &Recorder, word: &str) -> usize {
        rec.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, chunk, _, _)| chunk.matches(word).count())
            .sum()
    }

    /// A ranked read reads the 40 rows the question is most alike and says what it left behind: how
    /// many rows matched, how many were read, and that the rest ranked lower.
    #[test]
    fn a_ranked_read_takes_the_top_rows_and_says_what_it_left() {
        let (_d, tier) = planted(&[&["compaction"], &["cargo"]]);
        let rec: Arc<Recorder> = Arc::new(Recorder::default());
        let r = ask_ranked(
            a_sweep(400),
            rec.clone(),
            about_compaction(),
            None,
            Some(tier),
        );
        assert!(
            matches!(&r.outcome, letibot_transcript::ToolOutcome::Ok),
            "{:?}: {}",
            r.outcome,
            r.payload
        );
        // 40 rows, one pass: the forty most alike are the whole of what was read.
        assert_eq!(
            folded_with(&rec, "row "),
            40,
            "the read is the top 40 rows: {} chunk(s)",
            rec.seen.lock().unwrap().len()
        );
        assert_eq!(
            rec.seen.lock().unwrap().len(),
            1,
            "and forty rows go to one subagent"
        );
        assert_eq!(folded_with(&rec, "cargo"), 0, "nothing outside the top 40");
        assert!(
            r.payload.contains("ranked against all 100 row(s)")
                && r.payload.contains("the 40 most alike"),
            "the answer says what was ranked and what was read: {}",
            r.payload
        );
        assert!(
            r.payload
                .contains("the other 60 scored lower and were not read"),
            "and what it left behind: {}",
            r.payload
        );
    }

    /// A ranking whose cut sits in the body of the scores decides nothing, so every matched row is
    /// read - and the answer says that is why.
    #[test]
    fn a_thin_ranking_folds_every_matched_row() {
        let (_d, tier) = planted(&[&["compaction"], &["cargo"]]);
        // Every row carries the question's word: one score for all of them, no cut to make.
        let rows: Vec<TranscriptRow> = (0..100)
            .map(|i| {
                row(
                    0,
                    i,
                    &format!(
                        "row {i}: the compaction dropped the summary {}",
                        "x".repeat(400)
                    ),
                )
            })
            .collect();
        let rec: Arc<Recorder> = Arc::new(Recorder::default());
        let r = ask_ranked(rows, rec.clone(), about_compaction(), None, Some(tier));
        assert_eq!(
            folded_with(&rec, "row "),
            100,
            "every matched row is read when the ranking is thin"
        );
        assert!(
            r.payload.contains("too thin to cut with"),
            "and the answer says the ranking was thin: {}",
            r.payload
        );
        assert!(
            r.payload.contains("Read by a subagent over 100 row(s)"),
            "{}",
            r.payload
        );
        assert!(!r.payload.contains("ranked against all"), "{}", r.payload);
    }

    /// `all: true` is the way back to the whole fold, ranking and tier or not.
    #[test]
    fn all_true_folds_every_matched_row() {
        let (_d, tier) = planted(&[&["compaction"], &["cargo"]]);
        let rec: Arc<Recorder> = Arc::new(Recorder::default());
        let mut args = about_compaction();
        args["all"] = serde_json::json!(true);
        let r = ask_ranked(a_sweep(400), rec.clone(), args, None, Some(tier));
        assert_eq!(folded_with(&rec, "row "), 100, "all of them were read");
        assert!(
            folded_with(&rec, "cargo") > 0,
            "including the ones the ranking would have left"
        );
        assert!(
            r.payload.contains("`all: true` was asked for"),
            "{}",
            r.payload
        );
    }

    /// A box with no second tier folds, and says so only when the caller asked for a ranking: a
    /// digest that quietly read less than everything would otherwise be the failure nobody sees.
    #[test]
    fn no_tier_folds_and_only_explains_when_a_ranking_was_asked_for() {
        let rec: Arc<Recorder> = Arc::new(Recorder::default());
        let quiet = ask_ranked(a_sweep(400), rec.clone(), about_compaction(), None, None);
        assert!(
            !quiet.payload.contains("second similarity tier"),
            "a box with no tier says nothing about one: {}",
            quiet.payload
        );

        let mut args = about_compaction();
        args["top"] = serde_json::json!(30);
        let asked = ask_ranked(a_sweep(400), rec.clone(), args, None, None);
        assert!(
            asked.payload.contains("no second similarity tier"),
            "but a caller who asked for a ranking is told there was none: {}",
            asked.payload
        );
        assert_eq!(folded_with(&rec, "row "), 200, "both calls read them all");
    }

    /// `top` is clamped to the range a ranked read is worth making: 30 to 50, whatever is asked.
    #[test]
    fn top_is_clamped_to_the_range_a_ranked_read_is_worth() {
        let keep = |v: Option<u64>| match v {
            Some(v) => keep_top(&serde_json::json!({"top": v})),
            None => keep_top(&serde_json::json!({})),
        };
        assert_eq!(keep(None), 40, "the default");
        assert_eq!(keep(Some(10)), 30, "below the floor");
        assert_eq!(keep(Some(400)), 50, "above the ceiling");
        assert_eq!(keep(Some(45)), 45, "inside it");
    }

    /// ctrl-o mid a RANKED read (R449 on the other path): the parts not yet read move to a job of
    /// the session's table, and the settlement is the answer the ranked read would have given.
    #[test]
    fn a_promote_mid_ranked_read_moves_the_remaining_parts_to_a_job() {
        use crate::exec::{JobId, JobState, ProcessHost as _};
        let (_d, tier) = planted(&[&["compaction"], &["cargo"]]);
        let promote: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let runner: Arc<dyn DigestRunner> = Arc::new(PromoteMidFold {
            promote: Arc::clone(&promote),
            folds: Mutex::new(0),
        });
        let d = crate::backend::tempdir::TempDir::new();
        let host = Arc::new(crate::exec::HostProcesses::with_tree(
            d.path(),
            Box::new(crate::exec::NoScopes::new(
                "a digest job of jobs holds no process of this box",
            )),
        ));
        let backend = crate::backend::HostBackend::executable_with(d.path(), Arc::clone(&host))
            .expect("fixture root")
            .with_promote_channel(Arc::clone(&promote));
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(
            DigestTool::new(Arc::new(Rows(a_sweep(1_200))), runner).with_tier(Some(tier)),
        ))
        .unwrap();
        let rt = crate::runtime::ToolRuntime::new(reg, Box::new(backend));
        let r = rt.invoke(
            "t",
            &letibot_transcript::ToolCall {
                id: "c".into(),
                name: "digest".into(),
                arguments: about_compaction().to_string(),
            },
            &mut crate::NullToolSink,
        );
        let handle = match &r.outcome {
            letibot_transcript::ToolOutcome::Backgrounded { handle, .. } => handle.clone(),
            other => panic!("{:?}: {}", other, r.payload),
        };
        assert!(
            r.payload.contains("moved to the background with part 2 of"),
            "the ranked read's remaining parts moved: {}",
            r.payload
        );
        assert!(
            promote.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
            "the promote flag was taken, not left for the next call"
        );
        let jid = JobId(handle);
        let mut state = None;
        for _ in 0..500 {
            let view = host.job(&jid).expect("the handle is in the table");
            if !view.state.is_running() {
                state = Some(view.state);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(state, Some(JobState::Exited { code: 0 }));
        let report = host
            .settlement_note(&jid)
            .expect("the settlement carries the answer");
        assert!(
            report.contains("ranked against all 100 row(s)"),
            "the settlement is the ranked read's own answer: {report}"
        );
        assert!(report.contains("the 40 most alike were read"), "{report}");
    }
}
