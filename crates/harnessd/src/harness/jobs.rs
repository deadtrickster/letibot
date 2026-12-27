//! The jobs and tools this session reports: the table a head draws, the rows `/job` and `/tools`
//! print, and the live output read a pane is answered from.
use super::*;

impl Harness {
    /// The jobs this session has started, one line each, for `/job` with no argument, and for
    /// finding an id to pass to `/job ID`. Every run of whitespace becomes one space before the
    /// cut, because a heredoc carries newlines and a row meant to be one line would become two.
    pub(crate) fn one_line(command: &str, width: usize) -> String {
        let flat = command.split_whitespace().collect::<Vec<_>>().join(" ");
        if flat.chars().count() <= width {
            return flat;
        }
        let cut: String = flat.chars().take(width).collect();
        format!("{cut}…")
    }

    /// Which of the host's jobs a person would act on: one that was put in the background
    /// (`background` is `Some` exactly then) and anything still running, which is what ctrl-o
    /// moves. Every command runs in a job scope, so the host holds the whole session's history.
    pub(crate) fn worth_listing(j: &letibot_tools::exec::JobView) -> bool {
        j.background.is_some() || j.state.is_running()
    }

    /// The jobs this session started that are still running, as its own process host lists them.
    /// The one reading behind `live_jobs`, the child's turn-back and the hold's row, so a session
    /// cannot be described as holding something it is not.
    pub fn open_jobs(&self) -> Vec<letibot_tools::exec::JobView> {
        let Some(host) = self.runtime.backend.processes() else {
            return Vec::new();
        };
        host.jobs()
            .into_iter()
            .filter(|j| j.state.is_running())
            .collect()
    }

    /// Every process this session still holds open, by handle, from the two witnesses that have
    /// one: the store's rows - `Store::open_processes_of`, this session's own rows, which is the
    /// only read that costs one session rather than the store - and the live process host above. The
    /// union, because either can be the only one that knows: a row whose host has been rebuilt since,
    /// and a job the host has held since it spawned and whose row a settlement is still writing out.
    /// Over-reporting a job is recoverable (its ending rings a wake, and a message reaches the
    /// child); under-reporting one is a parent told work is done.
    pub fn open_processes(&self) -> Vec<String> {
        let mut open: Vec<String> = self.open_jobs().iter().map(|j| j.id.0.clone()).collect();
        let rows = match self.store() {
            Some(store) => match store.open_processes_of(&self.cfg.session_id) {
                Ok(rows) => rows,
                // A store that will not answer is a daemon with a worse problem than this read, and
                // the host's own table is still evidence: the wait is narrowed, never invented.
                Err(e) => {
                    eprintln!(
                        "  {} · its open processes could not be read ({e}); the live jobs alone \
                         are what this session is described by",
                        self.cfg.session_id
                    );
                    Vec::new()
                }
            },
            // No durable half, so nothing was ever recorded: the host's table is the whole answer.
            None => Vec::new(),
        };
        for p in rows {
            if !open.contains(&p.handle) {
                open.push(p.handle);
            }
        }
        open
    }

    /// The turn a child owes when its turn ended over jobs it started: one message naming them and
    /// the two ways out, and the child's own turn to wait on them or kill them before it answers.
    /// `None` when a layer dropped the sentence, and then no turn is opened.
    pub fn jobs_open_turn(
        &mut self,
        notice: &str,
        jobs: &[letibot_tools::exec::JobView],
    ) -> Result<Option<Reply>, HarnessError> {
        let ids: Vec<String> = jobs.iter().map(|j| j.id.0.clone()).collect();
        let facts = letibot_plugin::notice::Facts::Job { jobs: ids };
        let Some(text) = self.say(&facts, notice) else {
            return Ok(None);
        };
        self.compact_if_at_the_wall();
        self.trail.begin_turn();
        self.trail
            .say(Speaker::Agent, &text, Some(std::time::Instant::now()));
        self.submit_items_then(
            vec![TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            }],
            |_| {},
        )
        .map(Some)
    }

    /// The jobs, as data, for any head that asks: the same list `job_lines` prints, before it is
    /// prose. Every decision in it is the daemon's, so no head rebuilds these rows out of the
    /// event stream and no head needs its own copy of the rules.
    ///
    /// The RUNNING children's jobs ride the same table, each carrying the child's name. A head that
    /// shows a session shows the tree it is running: until now a job a child held was simply absent,
    /// and an empty pane over a building child reads as an idle session.
    pub fn job_entries(&self) -> Vec<letibot_sessionlog::protocol::JobEntry> {
        let mut out: Vec<letibot_sessionlog::protocol::JobEntry> =
            match self.runtime.backend.processes() {
                Some(host) => host
                    .jobs()
                    .iter()
                    .filter(|j| Self::worth_listing(j))
                    .map(Self::job_entry)
                    .collect(),
                None => Vec::new(),
            };
        out.extend(self.claude_tasks.rows().iter().map(|t| t.entry()));
        append_child_jobs(&mut out, self.subagents.as_ref());
        out
    }

    /// One job as the wire carries it. Pure, so the row can be asserted without a host: what this
    /// exists to pin is the name, and the honest emptiness of a job nobody named.
    pub(crate) fn job_entry(
        j: &letibot_tools::exec::JobView,
    ) -> letibot_sessionlog::protocol::JobEntry {
        letibot_sessionlog::protocol::JobEntry {
            id: j.id.0.clone(),
            command: Self::one_line(&j.command, 120),
            // The name the caller stated, or nothing. Never derived here either: a name this
            // listing invented would be the same defect one layer up from the tool.
            slug: j.slug.clone().unwrap_or_default(),
            // The session's own row; a child's is built by `append_child_jobs`, which names it.
            child: String::new(),
            how: j
                .background
                .as_ref()
                .map(|b| b.phrasing())
                .unwrap_or_default(),
            state: j.state.word(),
            running: j.state.is_running(),
            never_ran: j.state.never_ran(),
            // Read out of the COMMAND, not out of what has been captured. Nothing has to run to
            // know it, so a reader learns which running jobs cannot be watched before opening the
            // pane, rather than by finding an empty window and guessing why.
            redirect: letibot_tools::builtins::output_redirect_path(&j.command),
            produced: j.produced,
            // What the job's cgroup holds, from the kernel: a seat in a sandbox cannot see host
            // pids, so a job with 75 processes and 17 GiB must not read as "a stale handle".
            cgroup: letibot_tools::exec::scope::use_at(&j.scope.path)
                .map(|u| u.clause())
                .unwrap_or_default(),
            elapsed_ms: j
                .ran_for
                .unwrap_or(j.elapsed)
                .as_millis()
                .min(u64::MAX as u128) as u64,
        }
    }

    /// Install this session's live job-output read, which answers a head's `ReadJobOutput` while
    /// the worker is busy with a turn. It holds the process host and Claude Code's tasks, so a job
    /// neither holds answers `None` and the read is queued to the store.
    pub(crate) fn install_job_output_source(&self) {
        let host = self.runtime.backend.processes_arc();
        let list = host.clone();
        let (claude, claude_list) = (self.claude_tasks.clone(), self.claude_tasks.clone());
        self.session_registry.set_job_output_source(
            &self.cfg.session_id,
            Arc::new(move |job, offset| match claude.get(job) {
                Some(t) => Some(claude_task_window(&t, offset, JOB_OUTPUT_WINDOW).into_event(job)),
                None => live_job_output(host.as_deref()?, job, offset, JOB_OUTPUT_WINDOW),
            }),
        );
        // The list too: a head asks the moment it sees a job event, which is before the worker
        // refills the mailbox.
        let tasks = self.subagents.clone();
        self.session_registry.set_job_list_source(
            &self.cfg.session_id,
            Arc::new(move || {
                let mut rows: Vec<letibot_sessionlog::protocol::JobEntry> = list
                    .iter()
                    .flat_map(|host| host.jobs())
                    .filter(Harness::worth_listing)
                    .map(|j| Harness::job_entry(&j))
                    .collect();
                rows.extend(claude_list.rows().iter().map(|t| t.entry()));
                // The same table the model reads, or the pane and the session describe one tree two
                // ways — which is the defect this row of code exists to close.
                append_child_jobs(&mut rows, tasks.as_ref());
                rows
            }),
        );
    }

    /// Push the job table to the registry, where a head's `ListJobs` is answered from. Called
    /// wherever the table can have changed: a mailbox nobody refills is a stale answer that looks
    /// like a current one.
    pub fn publish_jobs(&self) {
        self.session_registry
            .set_jobs(&self.cfg.session_id, self.job_entries());
        // And the monitors, on the same refill: a head that asks after a round, a firing or a
        // retire reads this moment's table.
        self.session_registry
            .set_monitors(&self.cfg.session_id, self.monitor_entries());
    }

    /// This session's monitors as the wire carries them: every live one, then the ended ones
    /// newest last ([`MONITORS_ENDED_SHOWN`] of them), each with how it ended. A continuous monitor
    /// is one row however often it fired, with the count.
    ///
    /// Then its RUNNING children's, tagged — the same reading the tool gives, so the monitors pane
    /// shows the watches the tree is holding rather than one session's share of them.
    pub fn monitor_entries(&self) -> Vec<letibot_sessionlog::protocol::MonitorEntry> {
        let now = letibot_sessionlog::registry::now_ms();
        let mut out = match self.monitors.as_ref() {
            Some(monitors) => monitor_entries_of(&monitors.list(), &monitors.firings(), now),
            None => Vec::new(),
        };
        append_child_monitors(&mut out, self.subagents.as_ref(), now);
        out
    }

    /// One job, as `/job` draws it: `release-build · j65  running  4096 bytes  cargo test`, and
    /// `j65  running  …` for a job nobody named. One function, so the listing and the pane's own
    /// rows cannot spell a name two ways.
    pub(crate) fn job_row(j: &letibot_tools::exec::JobView) -> String {
        format!(
            "  {}  {}  {} bytes  {}",
            Self::job_name(j),
            // Not `state.word()`: a running job whose shell is gone says so on this row too,
            // or the operator's listing calls a live cgroup a live shell.
            j.state_phrase(),
            j.produced,
            Self::one_line(&j.command, 60)
        )
    }

    /// What a job is called on a row: `release-build · j65`, or just `j65` when nobody named it.
    /// The rule itself is [`letibot_tools::exec::JobView::label`], and the id is never dropped, so
    /// a job with no name draws exactly what it would draw without one.
    pub(crate) fn job_name(j: &letibot_tools::exec::JobView) -> String {
        j.label()
    }

    pub fn job_lines(&self) -> Vec<String> {
        let mut out = self.host_job_lines();
        let tasks = self.claude_tasks.rows();
        if !tasks.is_empty() {
            out.push(String::new());
            out.push(format!(
                "{} background task(s) of Claude Code's.",
                tasks.len()
            ));
            out.extend(tasks.iter().map(|t| {
                format!(
                    "  {}  {}  {}  {}",
                    t.id,
                    t.state,
                    t.kind,
                    Self::one_line(&t.what(), 60)
                )
            }));
        }
        out
    }

    fn host_job_lines(&self) -> Vec<String> {
        let Some(host) = self.runtime.backend.processes() else {
            return vec!["this session has no process host, so it has no jobs".into()];
        };
        let all = host.jobs();
        // The background ones, and whatever is still running. `host.jobs()` is every process this
        // session spawned, which is right for the host and wrong for a listing: three hundred
        // finished `grep` calls are not jobs anybody acts on.
        let jobs: Vec<_> = all.iter().filter(|j| Self::worth_listing(j)).collect();
        // `/job` lists what THIS session can end, so a child's rows are not mixed in. But an operator
        // who reads it while a child is building must not be told there are no jobs — that is the
        // same empty answer that misled the model — so the children are counted in one line, and the
        // jobs pane is named as where they are drawn with the child's name.
        let mut child_jobs: Vec<letibot_sessionlog::protocol::JobEntry> = Vec::new();
        append_child_jobs(&mut child_jobs, self.subagents.as_ref());
        let child_note = (!child_jobs.is_empty()).then(|| {
            format!(
                "and {} job(s) your RUNNING children hold — the jobs pane lists them with the \
                 child's name; `/job` here lists only what this session can end.",
                child_jobs.len()
            )
        });
        if jobs.is_empty() {
            // Still the whole answer: this session has no jobs, and the children have theirs.
            let mut out = vec!["no jobs. The model backgrounds a command with bash's `background: true`; ctrl-o moves the running one.".into()];
            if let Some(n) = child_note {
                out.push(String::new());
                out.push(n);
            }
            return out;
        }
        let mut out = vec![format!("{} job(s) this session has started.", jobs.len())];
        out.push(String::new());
        for j in &jobs {
            out.push(Self::job_row(j));
        }
        out.push(String::new());
        // The ones left out are counted, not hidden: a filtered listing that does
        // not say it filtered is a listing the reader draws wrong conclusions from.
        let hidden = all.len() - jobs.len();
        if hidden > 0 {
            out.push(format!(
                "{hidden} finished foreground command(s) not shown — every command runs \
                 in a job scope, and only the backgrounded and the still-running are \
                 jobs anybody acts on."
            ));
        }
        out.push("`/job ID` reads what one wrote.".into());
        if let Some(n) = child_note {
            out.push(String::new());
            out.push(n);
        }
        out
    }

    /// End a running job for the operator. Its completion reaches the model like any other kill,
    /// with the operator named as who did it.
    pub fn kill_job_for_operator(&self, job: &str) -> crate::slash::SlashReply {
        let fail = |line: String| crate::slash::SlashReply {
            lines: vec![line],
            ok: false,
        };
        // A subagent answers to its child session as well as to Claude Code's task id.
        let agent = self.claude_agent_of(job);
        let job = agent.as_deref().unwrap_or(job);
        if self.claude_tasks.get(job).is_some() || self.claude_tasks.agent(job).is_some() {
            return match self.claude_tasks.stop(job) {
                Ok(()) => crate::slash::SlashReply {
                    lines: vec![format!(
                        "asked Claude Code to stop `{job}`; its row settles when Claude Code says \
                         it ended"
                    )],
                    ok: true,
                },
                Err(why) => fail(why),
            };
        }
        if self.subagents.children().iter().any(|c| c.handle == job) {
            let by = letibot_tools::builtins::task::StopBy::Person;
            return match self.subagents.kill_by(job, by) {
                Ok(said) => crate::slash::SlashReply {
                    lines: vec![said],
                    ok: true,
                },
                Err(why) => fail(why),
            };
        }
        let Some(host) = self.runtime.backend.processes() else {
            return fail("this session has no process host, so it has no jobs".into());
        };
        let jid = letibot_tools::exec::JobId(job.to_string());
        let Some(view) = host.job(&jid) else {
            return fail(format!("no job `{job}` here; `/job` lists them"));
        };
        if !matches!(view.state, letibot_tools::exec::JobState::Running) {
            return fail(format!("`{job}` is not running: {}", view.state.word()));
        }
        let said = match host.kill_job_as(&jid, "the operator") {
            Ok(r) if r.survivors.is_empty() => crate::slash::SlashReply {
                lines: vec![format!(
                    "killed `{job}` ({}, {} process(es))",
                    r.mechanism,
                    r.observed.len()
                )],
                ok: true,
            },
            Ok(r) => fail(format!(
                "killed `{job}` but {} process(es) survived: {:?}",
                r.survivors.len(),
                r.survivors
            )),
            Err(e) => fail(format!("could not kill `{job}`: {e}")),
        };
        self.publish_jobs();
        said
    }

    pub fn job_output(&self, job: &str, offset: u64, limit: usize) -> Result<Vec<String>, String> {
        if let Some(t) = self.claude_tasks.get(job) {
            let w = claude_task_window(&t, offset, limit);
            let mut out = w.lines;
            if let Some(next) = w.next {
                out.push(format!("more: /job {job} --offset {next}"));
            }
            return Ok(out);
        }
        let Some(host) = self.runtime.backend.processes() else {
            return Err("this session has no process host, so it has no jobs".into());
        };
        let jid = letibot_tools::exec::JobId(job.to_string());
        let Some(view) = host.job(&jid) else {
            return Err(format!(
                "no job `{job}` here; `/job` with no argument lists them"
            ));
        };
        let slice = host
            .output(&jid, offset, limit)
            .map_err(|e| e.to_string())?;

        // A job that has written nothing is not an empty answer about its output: whether it is
        // still running decides what the silence means, and a job whose output was redirected HAS
        // written, so its window must say where rather than report megabytes as nothing at all.
        if slice.produced == 0
            && let Some(path) = letibot_tools::builtins::output_redirect_path(&view.command)
        {
            return Ok(vec![format!(
                "`{job}`'s output goes to `{path}`, not to its window — the capture is empty \
                 by construction ({}). Read the file, or `tail -n` it.",
                view.state.word()
            )]);
        }
        if slice.produced == 0 {
            return Ok(vec![if view.state.is_running() {
                format!("`{job}` is still running and has written nothing yet.")
            } else {
                format!("`{job}` {} and wrote nothing at all.", view.state.word())
            }]);
        }

        let mut out: Vec<String> = progress_lines(&slice.text());
        out.push(String::new());
        out.push(format!(
            "[{} — bytes {}..{} of {} produced{}]",
            view.state.word(),
            slice.from,
            slice.to,
            slice.produced,
            if slice.dropped > 0 {
                format!(", {} dropped off the front", slice.dropped)
            } else {
                String::new()
            }
        ));
        if slice.to < slice.produced {
            out.push(format!("more: /job {job} --offset {}", slice.to));
        }
        Ok(out)
    }

    /// What this session's commands get, for `/boundary`: the perimeter at this session's level
    /// with `[boundary]` applied, and the boundary this session's own probe measured — the
    /// config says what a command was meant to get, and the probe says what one got.
    pub fn boundary_lines(&self) -> Vec<String> {
        let measured = self.runtime.backend.boundary();
        match &self.cfg.perimeter {
            Some(p) => crate::perimeter::session_lines(
                p,
                &self.cfg.mode,
                &self.cfg.workspace,
                measured.as_ref(),
            ),
            None => crate::perimeter::lines_with_probe(
                letibot_tools::exec::seat::Level::of(self.cfg.parent_session_id.as_deref()),
                &self.cfg.mode,
                &self.cfg.workspace,
                measured.as_ref(),
            ),
        }
    }

    /// What this conversation can actually call, for `/tools`: the REGISTRY is what this daemon seated, while the PROMPT
    /// is what message zero announces and it is fixed the moment a transcript starts. So a restarted daemon has a new
    /// tool seated and unannounced, and the model cannot call it however the banner reads.
    pub fn tools_lines(&self) -> Vec<String> {
        let schemas = self.runtime.registry.schemas();
        let announced = tool_names(&self.prefix.tools_json);
        let seated: std::collections::BTreeSet<String> =
            schemas.iter().map(|s| s.name.clone()).collect();

        let mut out = vec![format!("{} tool(s) seated in this session.", schemas.len())];
        out.push(String::new());
        let mut by_name = schemas;
        by_name.sort_by(|a, b| a.name.cmp(&b.name));
        for s in &by_name {
            // A tool the prompt has never heard of is marked where the eye already
            // is, rather than only in a footnote below the list.
            let mark = if announced.contains(&s.name) {
                "  "
            } else {
                "! "
            };
            out.push(format!(
                "{mark}{:<14} {:<8} {}",
                s.name,
                format!("({})", s.access.as_str()),
                first_sentence(&s.description),
            ));
        }
        out.push(String::new());

        let missing: Vec<String> = seated.difference(&announced).cloned().collect();
        let stale: Vec<String> = announced.difference(&seated).cloned().collect();
        if missing.is_empty() && stale.is_empty() {
            out.push(
                "The prompt this conversation speaks announces exactly these, so \
                 everything seated is callable."
                    .into(),
            );
            return out;
        }
        if !missing.is_empty() {
            out.push(format!(
                "! {} seated but NOT ANNOUNCED: {}.",
                missing.len(),
                missing.join(", ")
            ));
            out.push(
                "  Message zero is fixed when a transcript starts, so a tool seated \
                 after this conversation began is one the model has never been told \
                 about — it cannot call it, whatever the banner says."
                    .into(),
            );
            out.push(
                "  `/compact` now forks onto the seated prompt and picks them up; \
                 `/reseat` does the same without waiting for the context to fill, and \
                 without summarising."
                    .into(),
            );
        }
        if !stale.is_empty() {
            out.push(format!(
                "! {} announced but NO LONGER SEATED: {}. The model may call these and \
                 will be told the tool is unknown.",
                stale.len(),
                stale.join(", ")
            ));
        }
        out
    }

    /// The jobs still running in this session's VM as it closes, which die with it. Called just
    /// before `close_backend`: each row is written lost and delivered so no restart reminds anyone,
    /// and watchers are told first so a racing settle cannot write its client's exit over the kill.
    pub fn jobs_lost_with_the_vm(&self) -> Vec<letibot_tools::exec::JobView> {
        let Some(host) = self.runtime.backend.processes() else {
            return Vec::new();
        };
        let lost: Vec<_> = host
            .jobs()
            .into_iter()
            .filter(|j| j.state.is_running())
            .collect();
        if lost.is_empty() {
            return lost;
        }
        if let Some(w) = &self.job_watch {
            w.killed_with_the_substrate(lost.iter().map(|j| j.id.0.clone()));
        }
        if let Some(store) = self.cfg.store_at().and_then(|at| at.open_existing().ok()) {
            for j in &lost {
                let row = JobRecord {
                    handle: j.id.0.clone(),
                    command: j.command.clone(),
                    how: String::new(),
                    state: VM_LOST.to_string(),
                    produced: j.produced,
                    elapsed_ms: j.elapsed.as_millis() as u64,
                    redirect: None,
                };
                let _ = store.put_job(&self.cfg.session_id, &row);
                let _ = store.deliver_job(&self.cfg.session_id, &row.handle);
            }
        }
        lost
    }

    /// The session's own scope, for a monitor the daemon declares on the session's
    /// behalf - the flowy listener. `None` when the backend cannot start processes,
    /// which is also when there are no monitors to declare it in.
    pub fn session_scope(&self) -> Option<letibot_tools::exec::ScopeId> {
        self.runtime
            .backend
            .processes()?
            .scope_for(letibot_tools::exec::ScopeKind::Session, None)
            .ok()
    }
}

/// Append the RUNNING children's jobs to a table this session built for itself. One function, so the
/// pushed table, the head's live read and the model's `job_list` cannot become three listings of one
/// tree. `child` is what makes each row safe to read: the handle belongs to the child's session, and
/// a row without the tag invites a `job_kill` that must be, and is, refused.
pub(super) fn append_child_jobs(
    rows: &mut Vec<letibot_sessionlog::protocol::JobEntry>,
    tasks: &dyn letibot_tools::builtins::task::TaskRunner,
) {
    for ch in tasks.child_hosts() {
        for j in ch.host.jobs().iter().filter(|j| Harness::worth_listing(j)) {
            let mut entry = Harness::job_entry(j);
            entry.child = ch.label.clone();
            // A child whose record says it is over is running nothing: its rows take that end, and
            // a `running` job row left by a daemon that stopped before the settle stops drawing as
            // live work under a finished child.
            if let Some(end) = &ch.ended {
                entry.state = end.clone();
                entry.running = false;
            }
            rows.push(entry);
        }
    }
}

/// The same for the watches a RUNNING child declared. A child with no monitor mechanism answers
/// `None`, which is not the same fact as a child with no monitors — here both add no rows, because
/// the listing says nothing about a child that has nothing to say.
fn append_child_monitors(
    rows: &mut Vec<letibot_sessionlog::protocol::MonitorEntry>,
    tasks: &dyn letibot_tools::builtins::task::TaskRunner,
    now_ms: u64,
) {
    for ch in tasks.child_hosts() {
        let Some(monitors) = ch.host.monitors() else {
            continue;
        };
        for entry in monitor_entries_of(&monitors.list(), &monitors.firings(), now_ms) {
            rows.push(letibot_sessionlog::protocol::MonitorEntry {
                child: ch.label.clone(),
                ..entry
            });
        }
    }
}
