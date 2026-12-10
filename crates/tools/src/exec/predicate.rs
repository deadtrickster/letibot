//! A process predicate that matches the process evaluating it, and the diagnosis that makes a
//! miss self-correcting in the same call: what it matches now and the handle-shaped verb that
//! does what was meant. The mechanism is [`super::scope`], and this module only annotates.

use letibot_code::shell::Word;
use letibot_transcript::text::clip_chars;

use super::host::Protected;

/// What a process predicate in a command would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// `pkill`, `killall`, `kill $(pgrep …)`. Destructive.
    Kill,
    /// Inside an `until`/`while` loop. Blocking.
    Wait,
    /// Just asks.
    Probe,
}

/// One process predicate found in a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Predicate {
    /// `pkill`, `pgrep`, `killall`, `ps|grep`.
    pub tool: String,
    /// The pattern as written.
    pub pattern: String,
    /// Whether it is matched against the whole command line (`-f`) or the process
    /// name. The distinction decides what it can hit and therefore what the
    /// diagnosis may claim.
    pub full_cmdline: bool,
    pub intent: Intent,
    /// R458 (mac1 #4225): the predicate is inside an `ssh` operand and runs on the FAR side.
    /// The remote shell that evaluates it holds the pattern in its own command line (and the
    /// ssh process carrying the operand holds it here), so a loop around it waits forever.
    pub remote: bool,
}

/// A process, or a command line, that a predicate currently matches. `pid` is `None` for the
/// witness the model is least likely to predict: the shell that will evaluate this very
/// command, whose `/proc/<pid>/cmdline` holds the text and therefore the pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Witness {
    pub pid: Option<u32>,
    /// A short name for what it is.
    pub what: String,
    /// The text that matched, clipped.
    pub excerpt: String,
    /// Why it being matched is a problem, in a sentence.
    pub why: String,
    /// Whether waiting for this to exit can never finish while the session runs.
    pub deadlock: bool,
    /// R458 (mac1 #4227): an `ssh` ARTIFACT - the far side's shell, or this box's `ssh` client -
    /// rather than the thing being watched. An artifact match is a notice with the escapes that
    /// work on a machine this harness cannot see, never a refusal of its own.
    pub ssh_artifact: bool,
}

/// One `ssh` call this session has made (R458, mac1 #4227): the transcript row it is on, the
/// destination, and the command the far side ran. A live client that call left behind - a
/// `nohup` launcher lingers - carries the operand in its own argv, so a notice that flags the
/// match can say which call started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshCall {
    pub seq: u64,
    pub target: String,
    pub operand: String,
}

/// The words after the `ssh` at `i`, up to the first shell separator. [`words`] has no stage
/// boundaries, so `while ssh h 'cmd'; do …; done` would otherwise carry the loop into the
/// operand, and a predicate in the loop body would be read a second time as the far side's.
fn ssh_operand_words(ws: &[String], i: usize) -> Vec<Word> {
    let end = ws[i + 1..]
        .iter()
        .position(|w| matches!(w.as_str(), ";" | "&" | "|" | "\n" | ")" | "$(" | "`"))
        .map(|p| i + 1 + p)
        .unwrap_or(ws.len());
    ws[i + 1..end]
        .iter()
        .map(|w| Word::Literal(w.clone()))
        .collect()
}

/// The `ssh` a command TEXT runs, as (destination, far-side command), read with the same word
/// reader the predicates use: a transcript row is text, so the history is read this way rather
/// than from argv.
pub fn ssh_in(command: &str) -> Option<(String, String)> {
    let ws = words(command);
    for i in 0..ws.len() {
        if basename(&ws[i]) != "ssh" {
            continue;
        }
        let argv = ssh_operand_words(&ws, i);
        let target = crate::intent::remote_target(&argv)?;
        let operand = crate::intent::remote_command(&argv)?;
        return Some((target, operand));
    }
    None
}

/// The `ssh` clients on this box as protected entries (R458, mac1 #4227): a live client's argv
/// IS the operand it carries, so a `pgrep -f` over command lines matches it - an artifact of the
/// call that started it, not the thing being watched. A client a recorded call matches is named
/// by that call's seq; `target` (this call's own destination, when it has one) keeps an operand
/// to another machine out of the same host's notice.
pub fn ssh_artifacts(
    processes: &[crate::exec::procs::ProcInfo],
    calls: &[SshCall],
    target: Option<&str>,
) -> Vec<Protected> {
    let mut out = Vec::new();
    for p in processes {
        if !crate::exec::procs::remote_client(&p.cmdline) {
            continue;
        }
        // The client's OWN destination must be the call's, as well as its operand: two calls to
        // different machines can carry the same text, and naming the wrong one is a wrong notice.
        let client = ssh_in(&p.cmdline);
        let call = client.as_ref().and_then(|(reached, carried)| {
            calls.iter().find(|c| {
                target.is_none_or(|t| t == c.target)
                    && c.target == *reached
                    && carried.contains(&c.operand)
            })
        });
        let why = match call {
            Some(c) => format!(
                "an `ssh` client this session started in call {} (to `{}`): its argv is that \
                 call's operand, so a pattern taken from it matches this client, not the \
                 process you are watching",
                c.seq, c.target
            ),
            None => "an `ssh` client on this box: its argv is the command it carries, so a \
                     pattern taken from that command matches this client, not the process you \
                     are watching"
                .into(),
        };
        out.push(Protected {
            pid: p.pid,
            comm: p.comm.clone(),
            cmdline: p.cmdline.clone(),
            why,
            outlives_the_turn: false,
            ssh_client: true,
            ssh_call: call.map(|c| c.seq),
        });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HazardKind {
    /// The predicate matches the shell evaluating it.
    SelfMatch,
    /// The predicate matches a process the harness owns or manages.
    Managed,
    /// A waiter on something that cannot exit while the session runs.
    Deadlock,
}

/// One predicate and everything it currently matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hazard {
    pub kind: HazardKind,
    pub predicate: Predicate,
    pub witnesses: Vec<Witness>,
}

/// The whole analysis of one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to say.
    Clear,
    /// The command runs and the model is told what its predicate also matches: the count it is
    /// about to read is inflated and it can correct for that without a second call.
    Annotate(Vec<Hazard>),
    /// The command does not run.
    Refuse(Vec<Hazard>),
}

impl Verdict {
    pub fn hazards(&self) -> &[Hazard] {
        match self {
            Verdict::Clear => &[],
            Verdict::Annotate(h) | Verdict::Refuse(h) => h,
        }
    }
}

/// Analyse a command against what the harness knows. `protected` is the harness's own pid, its
/// parent chain and whatever a daemon declared it manages; `command` is matched against itself
/// too, because the shell that evaluates it carries it in its own command line.
pub fn examine(command: &str, protected: &[Protected]) -> Verdict {
    let preds = predicates(command);
    if preds.is_empty() {
        return Verdict::Clear;
    }
    let mut hazards = Vec::new();
    for p in preds {
        let mut witnesses = Vec::new();

        // 1. The shell that will run this. Only for a full-command-line match: a
        //    predicate on the process NAME sees `sh`, not the command text, and
        //    claiming otherwise would be a diagnosis that is wrong. A predicate inside an
        //    `ssh` operand runs on the far side, where the remote shell holds the same text
        //    (and the ssh process here carries it) - the same hazard, said where it happens.
        if p.full_cmdline && matches(&p.pattern, command) {
            witnesses.push(Witness {
                pid: None,
                what: if p.remote {
                    "the shell the far side runs this operand in, and the ssh process \
                     carrying it"
                        .into()
                } else {
                    "the shell that will evaluate this command".into()
                },
                excerpt: clip(command, 160),
                why: if p.remote {
                    "the operand is a command on the machine `ssh` reaches: the pattern is in \
                     the remote shell's own command line, and in this box's ssh process too, \
                     so the far side's predicate always matches the waiter"
                        .into()
                } else {
                    "the command text is this shell's own /proc/<pid>/cmdline, so the \
                     predicate matches the process running it"
                        .into()
                },
                deadlock: p.intent == Intent::Wait,
                ssh_artifact: p.remote,
            });
        }

        // 2. What the harness owns and the model cannot see - including the `ssh` clients on
        //    this box (R458, mac1 #4227), whose argv is the command they carry, so a
        //    `pgrep -f` matches the client rather than the thing being watched.
        for e in protected {
            let hay = if p.full_cmdline { &e.cmdline } else { &e.comm };
            if hay.is_empty() || !matches(&p.pattern, hay) {
                continue;
            }
            witnesses.push(Witness {
                pid: Some(e.pid),
                what: if let Some(seq) = e.ssh_call {
                    format!("an `ssh` client of this session, started by call {seq}")
                } else if e.ssh_client {
                    "an `ssh` client on this box".into()
                } else {
                    e.comm.clone()
                },
                excerpt: clip(hay, 160),
                why: e.why.clone(),
                deadlock: e.outlives_the_turn && p.intent == Intent::Wait,
                ssh_artifact: e.ssh_client,
            });
        }

        if witnesses.is_empty() {
            continue;
        }
        let kind = if witnesses.iter().any(|w| w.deadlock) {
            HazardKind::Deadlock
        } else if witnesses.iter().any(|w| w.pid.is_none()) {
            HazardKind::SelfMatch
        } else {
            HazardKind::Managed
        };
        hazards.push(Hazard {
            kind,
            predicate: p,
            witnesses,
        });
    }

    if hazards.is_empty() {
        return Verdict::Clear;
    }
    if hazards
        .iter()
        .any(|h| matches!(h.predicate.intent, Intent::Kill | Intent::Wait))
    {
        Verdict::Refuse(hazards)
    } else {
        Verdict::Annotate(hazards)
    }
}

/// Does `pattern`, read the way `pgrep` reads it as an ERE, match `hay`? One that will not
/// compile falls back to a literal substring test, which is the conservative direction: the
/// question here is "could this hurt", and a broader test answers it.
fn matches(pattern: &str, hay: &str) -> bool {
    match regex::Regex::new(pattern) {
        Ok(re) => re.is_match(hay),
        Err(_) => hay.contains(pattern),
    }
}

/// An excerpt of a command for the row, on one line and never inside a character.
fn clip(s: &str, n: usize) -> String {
    clip_chars(s.trim(), n)
}

/// Split a command into words, shell separators as words of their own and quotes honoured. Not
/// a shell parser and does not need to be: it looks for the presence of a predicate, not an
/// evaluation, and `$( )` and backticks become separators so a `pgrep` inside one is a word.
fn words(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    let push = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                push(&mut cur, &mut out);
                out.push("$(".into());
            }
            '`' | ')' | '(' => {
                push(&mut cur, &mut out);
                out.push(c.to_string());
            }
            '|' | ';' | '&' | '\n' => {
                push(&mut cur, &mut out);
                out.push(c.to_string());
            }
            c if c.is_whitespace() => push(&mut cur, &mut out),
            c => cur.push(c),
        }
    }
    push(&mut cur, &mut out);
    out
}

/// Flags that take a value, so the value is not mistaken for the pattern.
const VALUED: &[&str] = &[
    "-u", "-U", "-g", "-G", "-P", "-s", "-t", "-e", "--signal", "-d", "--delay",
];

fn basename(w: &str) -> &str {
    w.rsplit('/').next().unwrap_or(w)
}

/// Every process predicate in a command, with what it would do - including the ones an `ssh`
/// operand runs on the FAR side (R458, mac1 #4225): `while ssh h 'pgrep -f X'; do …; done`
/// keeps the quoted operand as one word, so the far side's `pgrep` was invisible and the loop
/// never ended - the remote shell running the predicate holds the pattern in its own command
/// line, and so does the ssh process carrying it here. The operand is read as a command by
/// [`crate::intent::remote_command`], the same reader the kill case uses.
pub fn predicates(command: &str) -> Vec<Predicate> {
    let ws = words(command);
    let lowered: Vec<String> = ws.iter().map(|w| basename(w).to_string()).collect();
    // A predicate is a WAIT only where a `while`/`until` POLLS it - its condition, or its body.
    // A `for` over a fixed list is not a wait: it runs its body once per item and finishes, and a
    // `pgrep` after it is a look (mac1 #4535 refused `for p in 1916730; do ps …; done; … pgrep -af X`
    // as "this loop cannot terminate").
    let waits = wait_positions(&lowered);
    // A `kill` anywhere makes a `pgrep` in the same command a KILL: `kill $(pgrep
    // -f x)` is `pkill -f x` with more steps.
    let killing = lowered.iter().any(|w| w == "kill" || w == "xargs");
    let mut out = predicates_over(&ws, &lowered, &waits, killing);
    // The far side of every `ssh` in the line, once each. Its words are the operand's own -
    // `words` already removed the quoting - so the reader sees the command, not the quotes.
    for (i, w) in lowered.iter().enumerate() {
        if w != "ssh" {
            continue;
        }
        let argv = ssh_operand_words(&ws, i);
        let Some(remote) = crate::intent::remote_command(&argv) else {
            continue;
        };
        for mut p in predicates(&remote) {
            p.remote = true;
            // The local line's own verbs govern: a `kill` here kills what the far side found,
            // and a loop here waits on it (the far side's own loop is already read by the
            // recursion).
            p.intent = match p.intent {
                Intent::Kill => Intent::Kill,
                // A `ps | grep` reads whatever the local line does with the number: it is fed a
                // pattern, never a pid, so only a `kill` here kills something a `pgrep` found (R513).
                _ if killing && p.tool != "ps|grep" => Intent::Kill,
                _ if waits.get(i).copied().unwrap_or(false) => Intent::Wait,
                other => other,
            };
            out.push(p);
        }
    }
    out
}

/// Which words of one command are POLLED - inside a `while`/`until`'s condition, or inside a
/// `while`/`until`'s body - and are therefore a wait when a predicate sits there. A `for`/`select`
/// body is not a poll: it iterates a list and ends.
///
/// The shape is a small stack over the token stream, not a parser: `while`/`until` open a
/// condition that a `do` turns into a body, `for`/`select` open a body that is never a wait, and
/// `done` closes whichever is innermost. Nested means the OUTER while still counts (a `for` inside
/// a `while` body is polled).
fn wait_positions(lowered: &[String]) -> Vec<bool> {
    #[derive(Clone, Copy)]
    enum Frame {
        /// A `while`/`until` before its `do`: `true` for a wait, `false` for a `for`/`select`.
        Condition(bool),
        /// Between `do` and `done`.
        Body(bool),
    }
    let mut stack: Vec<Frame> = Vec::new();
    let mut out = vec![false; lowered.len()];
    for (i, w) in lowered.iter().enumerate() {
        match w.as_str() {
            "while" | "until" => stack.push(Frame::Condition(true)),
            "for" | "select" => stack.push(Frame::Condition(false)),
            "do" => {
                let waits = match stack.pop() {
                    Some(Frame::Condition(waits)) => waits,
                    other => {
                        if let Some(f) = other {
                            stack.push(f);
                        }
                        false
                    }
                };
                stack.push(Frame::Body(waits));
            }
            "done" => {
                stack.pop();
            }
            _ => {}
        }
        out[i] = stack.iter().any(|f| match f {
            Frame::Condition(waits) | Frame::Body(waits) => *waits,
        });
    }
    out
}

/// Every predicate in one command's own words, with no ssh operand read.
fn predicates_over(
    ws: &[String],
    lowered: &[String],
    waits: &[bool],
    killing: bool,
) -> Vec<Predicate> {
    let mut out = Vec::new();
    let mut saw_ps = false;
    for (i, w) in lowered.iter().enumerate() {
        // Whether THIS word sits where a `while`/`until` polls it (see [`wait_positions`]).
        let polled = waits.get(i).copied().unwrap_or(false);
        match w.as_str() {
            "ps" => saw_ps = true,
            "pgrep" | "pkill" => {
                let (pattern, full) = operand(&ws[i + 1..]);
                let Some(pattern) = pattern else { continue };
                let intent = if w == "pkill" || killing {
                    Intent::Kill
                } else if polled {
                    Intent::Wait
                } else {
                    Intent::Probe
                };
                out.push(Predicate {
                    tool: w.clone(),
                    pattern,
                    full_cmdline: full,
                    intent,
                    remote: false,
                });
            }
            "killall" | "pidof" => {
                let (pattern, _) = operand(&ws[i + 1..]);
                let Some(pattern) = pattern else { continue };
                out.push(Predicate {
                    tool: w.clone(),
                    pattern,
                    // `killall` matches the process NAME, so the shell running the
                    // command is not a witness and the diagnosis must not claim it.
                    full_cmdline: false,
                    remote: false,
                    intent: if w == "killall" {
                        Intent::Kill
                    } else if polled {
                        Intent::Wait
                    } else {
                        Intent::Probe
                    },
                });
            }
            "grep" | "egrep" | "fgrep" if saw_ps => {
                let (pattern, _) = operand(&ws[i + 1..]);
                let Some(pattern) = pattern else { continue };
                // A `ps | grep` only READS. `killing` is a `kill` ANYWHERE in the line, and
                // `ps aux | grep foo; kill -0 $!` is not a grep that kills. What decides is whether
                // this stage's output is fed to a kill later in the SAME pipeline
                // (`ps | grep x | xargs kill`) — the words after the pattern and before the next
                // `;`/`&`/newline, so neither the pattern itself nor a later command counts (R513).
                let after = &ws[i + 1..];
                let at = after
                    .iter()
                    .position(|w| *w == pattern)
                    .unwrap_or(after.len());
                let fed_to_a_kill = after[at + 1..]
                    .iter()
                    .take_while(|w| !matches!(w.as_str(), ";" | "&&" | "&" | ")" | "\n"))
                    .map(|w| basename(w))
                    .any(|w| matches!(w, "kill" | "pkill" | "killall"));
                out.push(Predicate {
                    tool: "ps|grep".into(),
                    pattern,
                    // `ps` prints whole command lines, so this one does see itself.
                    full_cmdline: true,
                    remote: false,
                    intent: if fed_to_a_kill {
                        Intent::Kill
                    } else if polled {
                        Intent::Wait
                    } else {
                        Intent::Probe
                    },
                });
            }
            _ => {}
        }
    }
    out
}

/// The first non-flag operand after a command word, and whether `-f` was seen.
fn operand(rest: &[String]) -> (Option<String>, bool) {
    let mut full = false;
    let mut i = 0;
    while i < rest.len() {
        let w = &rest[i];
        if w == "|" || w == ";" || w == "&" || w == ")" || w == "\n" {
            break;
        }
        if w == "-f" || w == "--full" || w == "-af" || w == "-fa" {
            full = true;
            i += 1;
            continue;
        }
        if VALUED.contains(&w.as_str()) {
            i += 2;
            continue;
        }
        if let Some(flag) = w.strip_prefix('-') {
            // `-9`, `-KILL`, `-Ei`, `--exact` and the rest: flags, and a combined
            // short flag may still carry the `f`.
            if !flag.is_empty() && !w.starts_with("--") && flag.contains('f') {
                full = true;
            }
            i += 1;
            continue;
        }
        return (Some(w.clone()), full);
    }
    (None, full)
}

/// The refusal body: the diagnosis, what it currently matches, and the command that does what
/// was meant. One function so the shape cannot drift between the kill and the wait case, since
/// a refusal missing the third part is one the model routes around. `seat` is what this session
/// holds, and the remedy names only those verbs (R513).
pub fn refusal(command: &str, hazards: &[Hazard], seat: crate::runtime::Seat) -> String {
    let mut s = String::new();
    s.push_str(
        "This command was NOT run: its process pattern matches the shell that runs it, \
         or a process this harness manages.\n\n",
    );
    for h in hazards {
        s.push_str(&format!(
            "`{} {}{}` ({}) currently matches:\n",
            h.predicate.tool,
            if h.predicate.full_cmdline { "-f " } else { "" },
            h.predicate.pattern,
            match h.predicate.intent {
                Intent::Kill => "it would kill these",
                Intent::Wait => "it would wait for these to go away",
                Intent::Probe => "it counts these",
            }
        ));
        for w in &h.witnesses {
            s.push_str(&format!(
                "  - {} {} — {}\n      {}\n",
                w.pid
                    .map(|p| format!("pid {p}"))
                    .unwrap_or("pid n/a".into()),
                w.what,
                w.why,
                w.excerpt
            ));
            if w.deadlock {
                s.push_str(
                    "      THIS LOOP CANNOT TERMINATE: that process does not exit while \
                     this session runs, so the condition never becomes false.\n",
                );
            }
        }
        s.push('\n');
    }
    s.push_str(&remedy(hazards, seat));
    s.push_str(&format!(
        "\n\nThe command as written was:\n  {}\n",
        clip(command, 400)
    ));
    s
}

/// What to call instead, and the point of the whole module: the alternative has no pattern, so
/// there is nothing that can match the caller. Every verb named is one this seat holds: a child
/// with `bash` has `job_wait`, `job_kill` and `job_list` ([`crate::runtime::BESIDE_BASH`]) and a
/// narrowed seat is told what it can still do (R513).
pub(crate) fn remedy(hazards: &[Hazard], seat: crate::runtime::Seat) -> String {
    // The handle verbs as this seat spells them, so a sentence is never advice it cannot take.
    let wait_tool = match seat.job_wait {
        true => {
            "`job_wait` takes `job` (a job id from `bash` or `job_list`) or `scope`, with a \
                 deadline whose expiry is reported as its own outcome, never as completion. "
        }
        false => "",
    };
    let kill_tool = match seat.job_kill {
        true => {
            "`job_kill` takes `job` (a job id from `bash` or `job_list`) or `scope` (`turn`, \
                 `session`, or an explicit scope's name) and kills that cgroup — every descendant \
                 included, with no pattern, so nothing can match the caller. "
        }
        false => "",
    };
    let listing = match seat.job_list {
        true => "`job_list` shows the ids. ",
        false => "",
    };
    let waiting = hazards.iter().any(|h| h.predicate.intent == Intent::Wait);
    if waiting {
        // A wait that an `ssh` ARTIFACT keeps alive (R458, mac1 #4225/#4227): the same rule, and
        // the two escapes that work on a machine this harness cannot see.
        if hazards.iter().any(|h| {
            h.predicate.intent == Intent::Wait && h.witnesses.iter().any(|w| w.ssh_artifact)
        }) {
            format!(
                "Wait on a HANDLE instead of a pattern — a background job you started is \
                 delivered to you when it ends. {wait_tool}When the wait is on the FAR side of an \
                 `ssh` the same rule holds, and the same two escapes work there: have the remote \
                 command leave a DONE-MARKER file and wait for the file rather than for the \
                 process (`until ssh h 'test -f /tmp/done'; do sleep 5; done`), or use the \
                 `[b]racket` trick inside the remote command (`pgrep -f '[m]y-pattern'`), so the \
                 pattern as written no longer matches the remote shell that runs it."
            )
        } else {
            format!(
                "Wait on a HANDLE instead of a pattern — or not at all: a background job you \
                 started is delivered to you when it ends. For anything else, {wait_tool}\
                 There is no pattern in it, so there is nothing that can match the waiter. \
                 {listing}"
            )
        }
    } else {
        format!(
            "Kill by HANDLE instead of by pattern. {kill_tool}{listing}A process this harness did \
             not start is found by pid and signalled, not matched by a pattern that also matches \
             the shell running it{}. Don't reach for a shell `kill`.",
            match seat.pkill {
                true => ", or belongs to the `pkill` tool: a pattern, a listing, then a pid",
                false => "",
            }
        )
    }
}

/// The note an admitted probe carries: a wrong number, not a refusal. A probe on the far side
/// of an `ssh` (R458, mac1 #4226) gets the same notice - the remote shell carrying the operand
/// is what inflates its count - and the escapes that work there rather than this box's
/// cgroup advice, which answers a question about a machine the far side cannot see.
pub fn annotation(hazards: &[Hazard]) -> String {
    let mut s = String::from(
        "this predicate also matches the process asking, so the count it returns is \
         inflated by at least one and is not a measurement of what you meant: ",
    );
    // Several predicates in one command each name the evaluating shell, and the note would say
    // "the evaluating shell (...), the evaluating shell (...)". Each witness once.
    let mut parts: Vec<String> = Vec::new();
    for h in hazards {
        for w in &h.witnesses {
            // An `ssh` artifact already names itself ("the shell the far side runs ...", or the
            // call that started a client); only the local shell needs the label.
            let label = match (w.pid, w.ssh_artifact) {
                (Some(p), _) => format!("pid {p}"),
                (None, true) => w.what.clone(),
                (None, false) => "the evaluating shell".into(),
            };
            let part = if w.ssh_artifact && w.pid.is_none() {
                label
            } else {
                format!("{label} ({})", w.what)
            };
            if !parts.contains(&part) {
                parts.push(part);
            }
        }
    }
    s.push_str(&parts.join(", "));
    // An `ssh` artifact - the far side's shell, or this box's client that carries an operand -
    // gets the escapes that work on the machine the pattern is matching against (R458, mac1
    // #4226/#4227), not advice about this box's cgroup, which cannot answer for either.
    if hazards
        .iter()
        .any(|h| h.witnesses.iter().any(|w| w.ssh_artifact))
    {
        s.push_str(
            ". From an `ssh` operand the same two escapes work: the `[b]racket` trick inside \
             the command (`pgrep -f '[m]y-pattern'`), or a DONE-MARKER file it leaves.",
        );
    } else {
        s.push_str(
            ". `job_list` answers the same question from cgroup membership, with no pattern.",
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protected(pid: u32, comm: &str, cmdline: &str, why: &str, outlives: bool) -> Protected {
        Protected {
            pid,
            comm: comm.into(),
            cmdline: cmdline.into(),
            why: why.into(),
            outlives_the_turn: outlives,
            ssh_client: false,
            ssh_call: None,
        }
    }

    fn ssh_client(pid: u32, cmdline: &str, call: Option<u64>) -> Protected {
        Protected {
            pid,
            comm: "ssh".into(),
            cmdline: cmdline.into(),
            why: "an `ssh` client this session started".into(),
            outlives_the_turn: false,
            ssh_client: true,
            ssh_call: call,
        }
    }

    #[test]
    fn t21_1_a_pkill_whose_pattern_matches_the_evaluating_shell_is_refused() {
        let cmd = "pkill -f harnessd";
        let v = examine(
            cmd,
            &[protected(
                384248,
                "harnessd",
                "/usr/bin/harnessd --port 9099",
                "this is the harness daemon this session runs inside",
                false,
            )],
        );
        let Verdict::Refuse(h) = &v else {
            panic!("must refuse: {v:?}")
        };
        let body = refusal(cmd, h, crate::runtime::Seat::default());
        // The diagnosis names WHAT IT CURRENTLY MATCHES, both the shell and the pid.
        assert!(
            body.contains("the shell that will evaluate this command"),
            "{body}"
        );
        assert!(body.contains("pid 384248"), "{body}");
        assert!(body.contains("harness daemon"), "{body}");
        // And it hands over the handle form, which has no pattern.
        assert!(body.contains("job_kill"), "{body}");
    }

    #[test]
    fn t21_2_a_waiter_on_the_model_server_is_a_deadlock_the_harness_can_see() {
        let cmd = "until pgrep -f llama-server; do sleep 2; done";
        let v = examine(
            cmd,
            &[protected(
                4242,
                "llama-server",
                "/opt/llama.cpp/llama-server --port 8080",
                "this is the model server serving this session",
                true,
            )],
        );
        let Verdict::Refuse(h) = &v else {
            panic!("must refuse: {v:?}")
        };
        assert_eq!(h[0].kind, HazardKind::Deadlock);
        let body = refusal(cmd, h, crate::runtime::Seat::default());
        assert!(body.contains("CANNOT TERMINATE"), "{body}");
        assert!(body.contains("model server serving this session"), "{body}");
        // The remedy is the WAIT VERB, not a better loop.
        assert!(body.contains("job_wait"), "{body}");
        assert!(
            !body.contains("job_kill"),
            "a waiter's remedy is not a kill: {body}"
        );
    }

    #[test]
    fn the_bracket_trick_still_self_matches_through_the_shell() {
        // `[h]arnessd` as an ERE does not match the literal `[h]arnessd` in the shell's own
        // cmdline, so this witness comes from the protected process and the diagnosis says
        // which. A guard that claimed the shell here would be wrong.
        let cmd = "until ps aux | grep -E '[h]arnessd'; do sleep 1; done";
        let v = examine(
            cmd,
            &[protected(
                384248,
                "harnessd",
                "/usr/bin/harnessd",
                "the harness daemon",
                false,
            )],
        );
        let Verdict::Refuse(h) = &v else {
            panic!("must refuse: {v:?}")
        };
        assert!(h[0].witnesses.iter().any(|w| w.pid == Some(384248)));
    }

    /// R458 (mac1 #4225): a predicate on the FAR side of an `ssh` is the same hazard, and the
    /// quoted operand kept it invisible - `words` hands `pgrep -f X` back as one word, so the
    /// loop waited on a process that could never be gone, because the remote shell running the
    /// predicate holds the pattern in its own command line. Measured live: the arangodb loop
    /// never exited for exactly this.
    #[test]
    fn a_waiter_on_a_pattern_inside_an_ssh_operand_is_the_same_deadlock() {
        let cmd = "while ssh arango 'pgrep -f arangod'; do sleep 5; done";
        let v = examine(cmd, &[]);
        let Verdict::Refuse(h) = &v else {
            panic!("a waiter on the far side must be refused: {v:?}")
        };
        assert_eq!(h[0].kind, HazardKind::Deadlock);
        assert!(
            h[0].predicate.remote,
            "the predicate is the far side's: {h:?}"
        );
        assert_eq!(h[0].predicate.pattern, "arangod");
        let body = refusal(cmd, h, crate::runtime::Seat::default());
        assert!(body.contains("CANNOT TERMINATE"), "{body}");
        assert!(body.contains("the far side"), "{body}");
        // The same remedy, and the two escapes that work on a machine this harness cannot see.
        assert!(body.contains("job_wait"), "{body}");
        assert!(body.contains("DONE-MARKER"), "{body}");
        assert!(body.contains("[b]racket"), "{body}");

        // A `ps | grep` operand is the same shape, and read the same way.
        let v = examine(
            "until ssh h 'ps aux | grep -E arango'; do sleep 2; done",
            &[],
        );
        let Verdict::Refuse(h) = &v else {
            panic!("a remote ps|grep waits too: {v:?}")
        };
        assert_eq!(h[0].predicate.tool, "ps|grep");
        assert!(h[0].predicate.remote);

        // With no loop around it, the far side's probe is a count: annotated, not refused -
        // and it gets the same self-match notice a local probe does (mac1 #4226), with the
        // escapes that work on the other machine. `job_list` cannot answer about that box.
        let v = examine("ssh h 'pgrep -f arangod'", &[]);
        let Verdict::Annotate(h) = &v else {
            panic!("a remote probe is a count, not a deadlock: {v:?}")
        };
        assert!(h[0].predicate.remote);
        let note = annotation(h);
        assert!(note.contains("the far side"), "{note}");
        assert!(
            note.contains("[b]racket") && note.contains("DONE-MARKER"),
            "the far side's escapes are named: {note}"
        );
        assert!(
            !note.contains("from cgroup membership"),
            "a remote probe is not answered by this box's cgroup: {note}"
        );

        // And a NAME predicate on the far side (`pgrep arangod`) matches process names there,
        // so the remote shell is not a witness and nothing is claimed.
        assert!(matches!(
            examine("ssh h 'pgrep arangod'", &[]),
            Verdict::Clear
        ));
    }

    /// R458 (mac1 #4227): the `pgrep -f` matches that are HARNESS ARTIFACTS, not real targets.
    /// A live `ssh` client on this box carries its operand in its own argv, so a local
    /// `pgrep -f` matches the client - a notice with the escapes, naming the call that started
    /// it by its transcript row, and never a refusal of its own.
    #[test]
    fn a_live_ssh_client_is_an_artifact_match_and_the_notice_names_the_call() {
        let cmd = "pgrep -f arangod";
        // The client a recorded call to the same host started (a `nohup` launcher lingers).
        let v = examine(
            cmd,
            &[ssh_client(4242, "ssh arango pgrep -f arangod", Some(412))],
        );
        let Verdict::Annotate(h) = &v else {
            panic!("an artifact match is a notice, not a refusal: {v:?}")
        };
        assert!(
            h[0].witnesses.iter().any(|w| w.ssh_artifact),
            "the client is named as an artifact: {h:?}"
        );
        let note = annotation(h);
        assert!(
            note.contains("call 412"),
            "the notice names the call: {note}"
        );
        assert!(
            note.contains("[b]racket") && note.contains("DONE-MARKER"),
            "the artifact's escapes are named: {note}"
        );
        assert!(!note.contains("from cgroup membership"), "{note}");

        // A client no recorded call names is still an artifact, said without a seq.
        let v = examine(cmd, &[ssh_client(4243, "ssh other pgrep -f arangod", None)]);
        let Verdict::Annotate(h) = &v else {
            panic!("{v:?}")
        };
        let note = annotation(h);
        assert!(note.contains("an `ssh` client on this box"), "{note}");

        // A NAME predicate does not see a client's argv, and nothing is claimed.
        assert!(matches!(
            examine(
                "pgrep arangod",
                &[ssh_client(4244, "ssh h pgrep -f arangod", Some(7))]
            ),
            Verdict::Clear
        ));
    }

    /// The same-host filter: an earlier operand to ANOTHER machine is not this call's artifact,
    /// even though its client carries the same text.
    #[test]
    fn an_earlier_operand_to_another_host_is_not_named_as_this_calls_artifact() {
        let calls = vec![
            SshCall {
                seq: 40,
                target: "other".into(),
                operand: "pgrep -f arangod".into(),
            },
            SshCall {
                seq: 41,
                target: "arango".into(),
                operand: "pgrep -f arangod".into(),
            },
        ];
        let procs = vec![
            proc_info(4242, "ssh", "ssh arango pgrep -f arangod"),
            proc_info(4243, "ssh", "ssh other pgrep -f arangod"),
        ];
        let artifacts = ssh_artifacts(&procs, &calls, Some("arango"));
        assert_eq!(
            artifacts.len(),
            2,
            "both clients are artifacts: {artifacts:?}"
        );
        let arango = artifacts.iter().find(|a| a.pid == 4242).unwrap();
        assert_eq!(arango.ssh_call, Some(41), "{arango:?}");
        let other = artifacts.iter().find(|a| a.pid == 4243).unwrap();
        assert_eq!(
            other.ssh_call, None,
            "another host's operand is not named: {other:?}"
        );
        // A process that is not a client is not an artifact at all.
        assert!(ssh_artifacts(&[proc_info(4244, "cargo", "cargo build")], &calls, None).is_empty());
    }

    /// The history is read from TEXT: a transcript row has a command, not an argv, and the
    /// operand stops at the loop's own separators.
    #[test]
    fn an_ssh_operand_is_read_from_the_command_text() {
        assert_eq!(
            ssh_in("ssh -p 22 arango 'pgrep -f arangod'"),
            Some(("arango".into(), "pgrep -f arangod".into()))
        );
        assert_eq!(
            ssh_in("while ssh h 'ps aux | grep -E arango'; do sleep 1; done"),
            Some(("h".into(), "ps aux | grep -E arango".into()))
        );
        assert_eq!(ssh_in("pgrep -f arangod"), None);
    }

    fn proc_info(pid: u32, comm: &str, cmdline: &str) -> crate::exec::procs::ProcInfo {
        crate::exec::procs::ProcInfo {
            pid,
            ppid: 0,
            start: 0,
            comm: comm.into(),
            cmdline: cmdline.into(),
            age: std::time::Duration::from_secs(1),
            state: 'S',
            cpu_ticks: 0,
            rss_kb: 0,
        }
    }

    #[test]
    fn a_bare_probe_runs_and_is_annotated_rather_than_refused() {
        // Instrument before you restrict: a self-matching `pgrep` produces a wrong
        // number, not a dead server.
        let v = examine("pgrep -f cargo | wc -l", &[]);
        let Verdict::Annotate(h) = &v else {
            panic!("a probe is not refused: {v:?}")
        };
        let note = annotation(h);
        assert!(note.contains("inflated by at least one"), "{note}");
        assert!(note.contains("job_list"), "{note}");
    }

    /// A one-shot LOOK is not a wait, whatever loops sit beside it (mac1 #4535). A child asked
    /// what one pid was doing with `for p in 1916730; do ps …; done; … pgrep -af X | grep -v
    /// pgrep | head -5` and was refused as "it would wait for these to go away … THIS LOOP CANNOT
    /// TERMINATE": the `for` iterates a FIXED list and ends, and the `pgrep` is after it. Red on
    /// the old rule, which made every predicate in a line containing `for`/`while`/`until` a wait.
    #[test]
    fn a_one_shot_look_beside_a_fixed_for_loop_is_not_a_wait() {
        let command = "for p in 1916730; do ps -o pid=,args= -p $p; done; \
                       pgrep -af \"build-unit-03-collapse-v4\" | grep -v pgrep | head -5";
        // Every predicate in it READS: the loop's own `ps`, the `pgrep`, the `grep` after it.
        let found = predicates(command);
        assert!(!found.is_empty(), "the command has predicates: {found:?}");
        for p in &found {
            assert!(
                !matches!(p.intent, Intent::Kill | Intent::Wait),
                "a one-shot look is neither a kill nor a wait: {p:?} in `{command}`"
            );
        }
        // And what a reader gets is the self-match NOTE, not a refusal: the pattern is in the
        // shell's own command line, which is worth saying and is not a deadlock.
        let v = examine(command, &[]);
        let Verdict::Annotate(h) = &v else {
            panic!("a one-shot look runs with a note: {v:?}")
        };
        assert!(h.iter().any(|h| h.kind == HazardKind::SelfMatch), "{h:?}");
        assert!(
            !h.iter().any(|h| h.kind == HazardKind::Deadlock),
            "nothing in it cannot terminate: {h:?}"
        );
    }

    /// A `for` over a fixed list is not a poll, so a predicate in its body is a look too - while a
    /// `while` body IS one, which is the half the rule exists for.
    #[test]
    fn a_fixed_for_body_is_not_a_poll_and_a_while_body_is() {
        let v = examine("for d in /a /b; do pgrep -f my-daemon; done", &[]);
        assert!(
            matches!(v, Verdict::Annotate(_)),
            "a fixed list ends: {v:?}"
        );
        let v = examine("while true; do pgrep -f my-daemon; sleep 5; done", &[]);
        assert!(
            matches!(v, Verdict::Refuse(_)),
            "a poll inside a while body waits: {v:?}"
        );
    }

    /// Two probes in one command name the evaluating shell once.
    #[test]
    fn two_probes_name_the_shell_once() {
        let v = examine("pgrep -f cargo | wc -l; pgrep -f rustc | wc -l", &[]);
        let Verdict::Annotate(h) = &v else {
            panic!("a probe is not refused: {v:?}")
        };
        assert!(h.len() >= 2, "both probes are hazards: {h:?}");
        let note = annotation(h);
        assert_eq!(note.matches("the evaluating shell").count(), 1, "{note}");
    }

    /// A `ps | grep` READS (R513). It was classed as a kill whenever the word `kill` appeared
    /// anywhere in the line, so `ps aux | grep foo; kill -0 $!` was reported as "it would kill
    /// these" about a grep that only counted; the intent is what consumes this stage's output, in
    /// the SAME pipeline. Red on the old rule for the first case (it answered `Kill`).
    #[test]
    fn a_ps_grep_that_reads_is_not_a_kill() {
        // A read, with a `kill` in a later command that consumes nothing from it.
        for command in [
            "ps aux | grep harnessd; kill -0 1234",
            "ps aux | grep kill",
            "ps aux | grep -v grep",
        ] {
            let found = predicates(command);
            let ps = found
                .iter()
                .find(|p| p.tool == "ps|grep")
                .unwrap_or_else(|| panic!("`{command}` has a ps|grep: {found:?}"));
            assert!(
                matches!(ps.intent, Intent::Probe),
                "`{command}` only reads, so it counts rather than kills: {:?}",
                ps.intent
            );
        }
        // And the pipeline that really does kill: `xargs kill` consumes the grep's output.
        for command in [
            "ps aux | grep my-server | xargs kill",
            "ps aux | grep my-server | awk '{print $2}' | xargs -r kill -9",
        ] {
            let found = predicates(command);
            let ps = found
                .iter()
                .find(|p| p.tool == "ps|grep")
                .unwrap_or_else(|| panic!("`{command}` has a ps|grep: {found:?}"));
            assert!(
                matches!(ps.intent, Intent::Kill),
                "`{command}` feeds the grep's output to a kill: {:?}",
                ps.intent
            );
        }
        // The far side is read by the same rule, and the local line's `killing` does not upgrade
        // a `ps|grep` whose output nothing there consumes.
        let found = predicates("ssh h 'ps aux | grep arango'; kill -0 99");
        let ps = found
            .iter()
            .find(|p| p.tool == "ps|grep" && p.remote)
            .expect("the far side's read is a predicate");
        assert!(
            matches!(ps.intent, Intent::Probe),
            "a remote ps|grep reads: {:?}",
            ps.intent
        );
    }

    #[test]
    fn kill_of_a_pgrep_substitution_is_a_kill() {
        let ps = predicates("kill -9 $(pgrep -f my-server)");
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].intent, Intent::Kill);
        assert_eq!(ps[0].pattern, "my-server");
        assert!(ps[0].full_cmdline);
    }

    #[test]
    fn a_command_with_no_process_predicate_is_clear() {
        assert_eq!(examine("cargo test --workspace", &[]), Verdict::Clear);
        assert_eq!(examine("grep -rn 'pkill' docs/", &[]).hazards().len(), 0);
    }

    #[test]
    fn killall_matches_the_process_name_and_the_diagnosis_does_not_claim_the_shell() {
        // `killall` reads /proc/<pid>/comm, so the command text is not a witness
        // and saying it was would be a wrong diagnosis in a refusal.
        let v = examine(
            "killall llama-server",
            &[protected(
                7,
                "llama-server",
                "/opt/llama-server --port 8080",
                "the model server",
                false,
            )],
        );
        let Verdict::Refuse(h) = &v else {
            panic!("{v:?}")
        };
        assert!(h[0].witnesses.iter().all(|w| w.pid.is_some()), "{h:?}");
    }

    #[test]
    fn a_valued_flag_is_not_mistaken_for_the_pattern() {
        let ps = predicates("pkill -u dead -f stale-worker");
        assert_eq!(ps[0].pattern, "stale-worker");
        assert!(ps[0].full_cmdline);
    }

    #[test]
    fn a_quoted_pattern_keeps_its_spaces() {
        let ps = predicates("pkill -f 'python train.py'");
        assert_eq!(ps[0].pattern, "python train.py");
    }

    #[test]
    fn an_uncompilable_pattern_falls_back_to_a_literal_test_rather_than_passing() {
        // `[` alone will not compile as an ERE. The conservative direction here is
        // a broader test, not a silent clear.
        assert!(matches("a[b", "xxa[byy"));
    }
}
