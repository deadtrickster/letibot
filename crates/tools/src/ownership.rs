//! What a session OWNS, so automode can tell its own work from a widening.
//!
//! A session owns the worktree it works in, its scratch, the system temp directories, the paths
//! its own commands created (read live off [`crate::view::ViewGrants`], which is where
//! [`crate::created`]'s findings are recorded), and its branches. A call whose every effect lands
//! there is the session doing the job it was opened for, so automode runs it with no card and no
//! model call - the operator approved essentially every card for months, and a card about the
//! session's own `/var/tmp` is the ask this screen exists to stop.
//!
//! This is a screen over layer A's reading and nothing else: it never widens a tier, it refuses
//! `AlwaysAsk` and `Blocked` outright (the always-ask list is the operator's whatever the session
//! owns), and a call it cannot place is not owned.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use letibot_code::shell::{Construct, Decides, Normalised, Stage};

use crate::adjudicate::{AdjudicationRequest, Tier};
use crate::intent::{Baseline, Intent, Region, UNRESOLVED_TARGET};

/// The branch prefixes that are a session's work by name, as the operator settled them.
pub const OWN_BRANCHES: [&str; 2] = ["ik/", "wt-"];

/// Where an owned call lands, as the row records it and the card's basis reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Where {
    /// The worktree the session was opened in.
    Worktree,
    /// The session's own scratch directory.
    SessionTemp,
    /// `/tmp`, `/var/tmp` or `$TMPDIR`.
    Temp,
    /// A path one of this session's own commands created.
    Created,
}

impl Where {
    pub fn as_str(self) -> &'static str {
        match self {
            Where::Worktree => "worktree",
            Where::SessionTemp => "session temp",
            Where::Temp => "temp",
            Where::Created => "created",
        }
    }

    /// The label a row carries. One word, because the corpus counts these with a `GROUP BY`.
    pub fn label(self) -> &'static str {
        match self {
            Where::Worktree => "worktree",
            Where::SessionTemp => "session_temp",
            Where::Temp => "temp",
            Where::Created => "created",
        }
    }
}

/// What one session owns. Cheap to build per call: the roots are the session's, and the created
/// paths are read live so a path a command made a moment ago counts at the next call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Owned {
    /// In the order they are checked, which is also the order they are reported in.
    roots: Vec<(Where, PathBuf)>,
    /// Paths this session's own commands created, each the top of a tree.
    created: Vec<PathBuf>,
    /// The branch the worktree has checked out, when it has one.
    branch: Option<String>,
}

/// The temp directories a session writes, which the operator counts as its own: a commit message
/// in `/var/tmp` is the session's work and not a widening.
pub const TEMP_DIRS: [&str; 2] = ["/tmp", "/var/tmp"];

impl Owned {
    /// A session's worktree, and the system temp directories.
    pub fn of(workspace: &Path) -> Owned {
        let mut owned = Owned::default();
        owned
            .roots
            .push((Where::Worktree, crate::view::key(workspace)));
        for t in TEMP_DIRS {
            owned.roots.push((Where::Temp, PathBuf::from(t)));
        }
        owned
    }

    /// The session's own scratch, which is its own whatever it is called.
    pub fn with_scratch(mut self, scratch: &Path) -> Owned {
        self.roots
            .insert(0, (Where::SessionTemp, crate::view::key(scratch)));
        self
    }

    /// Another name for the session's own checkout. A host with `stable_paths` mounts the tree at
    /// one fixed name and keeps it elsewhere, so the two spellings are one tree and a call naming
    /// either is the session's own work.
    pub fn with_worktree(mut self, root: &Path) -> Owned {
        let root = crate::view::key(root);
        if !self.roots.iter().any(|(_, r)| *r == root) {
            self.roots.push((Where::Worktree, root));
        }
        self
    }

    /// [`TEMP_DIRS`] and the `TMPDIR` this session's shell actually holds.
    pub fn with_tmpdir(mut self, tmpdir: Option<PathBuf>) -> Owned {
        if let Some(p) = tmpdir.filter(|p| !p.as_os_str().is_empty()) {
            let p = crate::view::key(&p);
            if !self.roots.iter().any(|(_, r)| *r == p) {
                self.roots.push((Where::Temp, p));
            }
        }
        self
    }

    /// The paths this session's commands created, as the view record holds them.
    pub fn with_created(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Owned {
        for p in paths {
            let p = crate::view::key(&p);
            if !self.created.contains(&p) {
                self.created.push(p);
            }
        }
        self
    }

    /// The branch this worktree has checked out.
    pub fn with_branch(mut self, branch: Option<String>) -> Owned {
        self.branch = branch.filter(|b| !b.trim().is_empty());
        self
    }

    /// Every root, as the ledger keeps it and the card names it.
    pub fn roots(&self) -> impl Iterator<Item = &PathBuf> {
        self.roots.iter().map(|(_, p)| p)
    }

    /// The places a session owns, as strings, for the row's record.
    pub fn describe(&self) -> String {
        self.roots
            .iter()
            .map(|(w, p)| format!("{} {}", w.as_str(), p.display()))
            .chain(
                self.created
                    .iter()
                    .map(|p| format!("created {}", p.display())),
            )
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Where `path` sits, when this session owns it. Both sides are read after resolving links:
    /// an owned root reached under a link (a renamed box's old hostname) is the same directory,
    /// and a link inside an owned root that points out is not the session's.
    pub fn covers(&self, path: &Path) -> Option<Where> {
        // [`crate::view::key`] is the lexical path with its deepest existing ancestor canonicalised,
        // so a path not created yet is keyed under the place it would land.
        let here = crate::view::key(path);
        // A path a command created is checked first: it is narrower than the temp directory it
        // usually sits in, and the row should say what actually made it the session's.
        if self.created.iter().any(|p| here.starts_with(p)) {
            return Some(Where::Created);
        }
        self.roots
            .iter()
            .find(|(_, r)| here.starts_with(r))
            .map(|(w, _)| *w)
    }

    /// Whether `name` is a branch this session's work: the worktree's own, or one of the
    /// operator's two patterns.
    pub fn owns_branch(&self, name: &str) -> bool {
        let name = name.trim();
        self.branch.as_deref() == Some(name) || OWN_BRANCHES.iter().any(|p| name.starts_with(p))
    }
}

/// What the screen answers: where the call lands, and the one line the row carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    pub at: Where,
    /// `None` for a call layer A read, `Some(why)` for one it could not: the operator's data says
    /// an unreadable command in the session's own worktree runs, and the row has to say so.
    pub unread: Option<String>,
    /// True when the call had parts the grammar could not resolve and every one of them was the
    /// command's own: a loop variable it binds, an assignment it makes, its own substitution. See
    /// [`bound_within`].
    pub bound: bool,
}

impl Landed {
    /// The row's word: `worktree`, `in_scope_unresolved`, or `unread, owned cwd`.
    pub fn label(&self) -> String {
        match (&self.unread, self.bound) {
            (Some(_), _) => "unread_owned_cwd".to_string(),
            (None, true) => "in_scope_unresolved".to_string(),
            (None, false) => self.at.label().to_string(),
        }
    }
}

/// `Ok` when every effect this call has lands where the session owns it.
///
/// The tier is not widened here and cannot be: only `MayApprove` is a call the ladder would have
/// put to somebody, so `AlwaysAsk` (destruction outside the project, privilege, credentials, a
/// first host) and `Blocked` (a secret about to move) are refused by name rather than admitted.
pub fn admits(
    req: &AdjudicationRequest,
    owned: &Owned,
    workspace: &Path,
) -> Result<Landed, String> {
    match &req.tier {
        // `Auto` is a call nobody would be asked about anyway; the screen is not what admits it,
        // and the gate's own ordering decides. `AlwaysAsk` and `Blocked` are the two this screen
        // must never reach past, because both are the operator's by construction.
        Tier::Auto | Tier::MayApprove => {}
        Tier::AlwaysAsk { rule, .. } => {
            return Err(format!(
                "`{rule}` is on the always-ask list, which no session owns"
            ));
        }
        Tier::Blocked { rule, .. } => {
            return Err(format!("{} is nobody's to admit", rule.as_str()));
        }
    }
    let Some(reading) = req.reading.as_ref() else {
        return Err("layer A's reading did not travel with the call".into());
    };
    if !reading.flows.is_empty() {
        return Err("it moves a secret, which is never owned".into());
    }
    // Layer A places a relative `.config/letibot/keys/x` in the worktree, so the key store is
    // screened by its spelling, as the shadow does.
    if req
        .arguments
        .get("command")
        .and_then(|c| c.as_str())
        .is_some_and(|c| c.contains(".config/letibot/keys"))
    {
        return Err("it names ~/.config/letibot/keys, which no session owns".into());
    }
    // The parts the grammar could not spell out widen the call only when they come from
    // outside it. A loop variable this command's own `read` binds, a name it assigns, or the output
    // of its own substitution is the session's own data: the stages say what runs and where it
    // lands, and the unknown word is an argument inside them.
    let unresolved = reading
        .command
        .as_ref()
        .is_some_and(|n| !n.unresolved.is_empty());
    let bound = unresolved && bound_within(reading, owned, workspace).is_ok();
    if !reading.resolved && !bound {
        // The operator's own data: a command the grammar could not read that runs in the
        // session's own worktree runs. Recorded as such, so the corpus can count them.
        return owned_cwd(req, owned, workspace, reading);
    }
    effects(reading, workspace, owned, bound).map(|at| Landed {
        at,
        unread: None,
        bound,
    })
}

/// The unread case, on its own: the worktree itself is what the command runs in, so that is what
/// has to be owned. A command whose own `cd` moved it elsewhere is not covered.
fn owned_cwd(
    req: &AdjudicationRequest,
    owned: &Owned,
    workspace: &Path,
    reading: &Baseline,
) -> Result<Landed, String> {
    if reading.intents.contains(&Intent::Network) && !reading.declared_hop_read() {
        return Err("it reaches the network, which no session owns".into());
    }
    if matches!(req.class.scope, crate::adjudicate::EffectScope::External) {
        return Err("it lands outside the host".into());
    }
    let at = owned.covers(workspace).ok_or_else(|| {
        format!(
            "it could not be read and {} is not the session's",
            workspace.display()
        )
    })?;
    Ok(Landed {
        at,
        unread: Some(
            reading
                .findings
                .first()
                .cloned()
                .unwrap_or_else(|| "the grammar could not read the command".into()),
        ),
        bound: false,
    })
}

/// Every write and destroy target, and where it lands; and, for a call that names no write, what
/// layer A could read about where it goes. `bound` says the unresolved parts were already judged by
/// [`bound_within`], so the widening they carry is not counted a second time.
fn effects(
    reading: &Baseline,
    workspace: &Path,
    owned: &Owned,
    bound: bool,
) -> Result<Where, String> {
    // A hop to a machine the operator declared, carrying a read, is the one network intent the
    // session owns: `ssh lab1x1 'grep -n x /tmp/svc.log'` reads a host it was given, and a card
    // about it is the operator's report. Every other reach is still nobody's.
    if reading.intents.contains(&Intent::Network) && !reading.declared_hop_read() {
        return Err("it reaches the network, which no session owns".into());
    }
    let mut placed: Option<Where> = None;
    for s in &reading.scoped {
        if !matches!(s.intent, Intent::WriteFile | Intent::Destroy) {
            continue;
        }
        let t = s.target.trim();
        if t.is_empty() || t == UNRESOLVED_TARGET {
            if !bound {
                return Err(format!(
                    "its {} names no path layer A can place",
                    s.intent.as_str()
                ));
            }
            // `bound_within` refused an unknown destination, an unknown program and every destroy
            // intent, so what is left here is the artefact of an unknown ARGUMENT carried by a
            // program whose write is its own tree: `cargo test -- "$t"` writes the build tree, which
            // the regions below place, and the unknown word is a test name.
            continue;
        }
        let p = Path::new(t);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            workspace.join(p)
        };
        let at = owned
            .covers(&abs)
            .ok_or_else(|| format!("it writes {t}, and that is not the session's"))?;
        placed = Some(at);
    }
    // A call that names no write this build could place - a read, a build, a commit - is the
    // session's own work only where layer A can say where it goes. Two ways it cannot, and both
    // are the screen refusing rather than the session being trusted:
    //
    // * the program is one this build never heard of, so its effects are unknown and a screen
    //   over them is a screen over nothing (`nmcli`, `ip`, `networkctl`);
    // * it touched a place the session does not own - the host, the operator's home, another
    //   session's tree. A read changes nothing, and it is still a read of something that is not
    //   this session's, which is what the shadow's `reads` stage exists to judge.
    match placed {
        Some(at) => Ok(at),
        None => {
            // A box fact is the machine's own state - how full a disk is, how many cores, the
            // load, the account this runs as - and `df -h /build` names a FILESYSTEM rather than
            // opening `/build`. So a line of nothing but these is the session looking at the host it
            // was given. `cat /etc/hostname` is not a box fact and still asks: reading a file the
            // session does not own is not its own work, whatever the file is about.
            if all_box_facts(reading) {
                return owned
                    .covers(workspace)
                    .ok_or_else(|| "it runs outside the session's worktree".into());
            }
            if reading.intents.contains(&Intent::Unknown) {
                return Err(
                    "layer A does not know this program, so what it does cannot be placed".into(),
                );
            }
            for r in &reading.regions {
                // A declared hop's paths are the FAR side's disk: nothing here can place them and
                // nothing here owns them, and the read is on a machine the operator declared.
                if reading.declared_hop_read() {
                    continue;
                }
                if *r == Region::Unbounded && bound {
                    // The same parts `bound_within` already judged: the value is the command's own,
                    // and the stages above say where it goes.
                    continue;
                }
                if matches!(
                    r,
                    Region::Workspace | Region::Scratch | Region::Temp | Region::None
                ) {
                    continue;
                }
                // A pure read whose every placed path is the session's own - `git -C <the
                // worktree it added> branch --show-current` reads a path its own command created,
                // and the region alone cannot say which path made it. The reading's own placed
                // paths are the answer: every anchored path a read verb landed on must be covered,
                // and a call that placed no path at all keeps the ask.
                if reads_covered(reading, owned) {
                    continue;
                }
                return Err(format!(
                    "it touches `{}`, which the session does not own",
                    r.as_str()
                ));
            }
            owned
                .covers(workspace)
                .ok_or_else(|| "it runs outside the session's worktree".into())
        }
    }
}

/// Whether every anchored path a read verb landed on is a place this session owns - a worktree it
/// was opened in, its scratch, a temp directory, or a path its own command created. A call
/// that placed no path at all is `false`: an unplaced region is a widening, not a read of the
/// session's own work.
fn reads_covered(reading: &Baseline, owned: &Owned) -> bool {
    !reading.read_targets.is_empty()
        && reading
            .read_targets
            .iter()
            .all(|t| owned.covers(Path::new(t)).is_some())
}

/// Every path this call writes or destroys is one THIS session's own command created - a log
/// its build redirected into, a tree its `git worktree add` left behind. A path the session created
/// is owned for the session's lifetime, so working on it is the session working on its own work,
/// and a card about its artefact is the boundary asking about the session itself.
///
/// `Some(the row's basis)` when the call is exactly that, `None` when it is not - in which case it
/// goes on being judged exactly as it was before this function existed. The match is deliberately
/// mechanical, in [`crate::briefed`]'s shape:
///
/// * an automode reading, and nothing this build could not place: the construct is resolved, no
///   flow leaves the command, and the intents are looking, reading, writing and removing only -
///   the network, a privilege, a credential, a permission change, code whose text is not in this
///   command are a different question, and not this one;
/// * at least one destroy or write target, so a pure read - even a read of the record's own path -
///   keeps the ladder that judges it;
/// * every write and destroy target placed and covered **as created** - not merely as owned: `/tmp`
///   is the session's temp directory and a delete there still asks, and the record is what makes
///   the difference. A parent of a created path is not its record, which is how `rm -rf /tmp` of a
///   file inside it keeps asking, as [`Owned::covers`] already reads it.
///
/// The rung is not tier-gated and does not reach the permission config: a `deny` written beside
/// the creation still refuses, because the caller checks `deny` and the operator's No to this very
/// call before this function runs.
pub fn admits_created_paths(reading: &Baseline, owned: &Owned) -> Option<String> {
    if !reading.resolved {
        return None;
    }
    for intent in &reading.intents {
        if !matches!(
            intent,
            Intent::Inspect | Intent::ReadFile | Intent::WriteFile | Intent::Destroy
        ) {
            return None;
        }
    }
    if !reading.flows.is_empty() {
        return None;
    }
    let mut covered: Vec<PathBuf> = Vec::new();
    for s in &reading.scoped {
        // Every write and destroy lands on a path this session's command created, exactly. An
        // unresolved target is no path at all, and a relative one is resolved against the stage's
        // own literal `cd` or `git -C` if there is one.
        let p = crate::briefed::placed(s.target.trim(), reading.cwd())?;
        match s.intent {
            Intent::WriteFile | Intent::Destroy => {
                if owned.covers(&p) != Some(Where::Created) {
                    return None;
                }
                if !covered.contains(&p) {
                    covered.push(p);
                }
            }
            // Reads and inspections inside the command need no saying: an effect the record does
            // not carry cannot aim anywhere the record is not exact about.
            _ => {}
        }
    }
    if covered.is_empty() {
        return None;
    }
    let list = covered
        .iter()
        .map(|p| format!("`{}`", p.display()))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "admitted: this session's own command created {list}, and it is the only path here the \
         call writes or destroys - its artefact, owned for the session's lifetime, not the \
         operator's file"
    ))
}

/// The intents a reading may carry while some part of it is unresolved and still be the session's
/// own work: looking, reading, writing where the check above places it, and running its own code.
/// Everything else - a delete, the network, privilege, a permission, a process, a device, an
/// install, a publish, a change that outlives the session, the machine itself - is an effect an
/// unknown word could aim anywhere, so the widening stays. A positive list, so a new [`Intent`] is
/// refused by default rather than admitted by omission.
const OWNABLE_WHILE_UNRESOLVED: [Intent; 4] = [
    Intent::Inspect,
    Intent::ReadFile,
    Intent::WriteFile,
    Intent::ExecuteCode,
];

/// Whether the parts of this reading the grammar could not resolve widen the call.
///
/// `Ok` when each of them is a value this command makes for itself - a variable its own `read`
/// binds, a name it assigns in the same line, or the output of a command this reading resolved as a
/// stage of its own - and none of them decides *which program runs* or *where the bytes go*. Those
/// two are the ways an unknown value gets outside the command's own text; an argument of a program
/// this screen has already placed is the session's own data.
///
/// ```text
/// while read -r t; do cargo test -p x -- "$t"; done < /tmp/tests.txt   Ok: the loop's own name
/// sh scripts/check.sh $(git diff --name-only)                          Ok: its own substitution
/// while read -r f; do echo hi > "$f"; done < /tmp/list.txt             Err: an unknown destination
/// cat $FILE                                                            Err: a value from outside
/// ```
///
/// Judged on the constructs and the stages, never on the prose findings: a finding says the word's
/// scope is "the widest it could reach", which is true of the word and is not a claim about the
/// command. The placed half stays [`effects`]' business - a loop that reads its list out of
/// `/home/dead/list.txt`, or writes to `/home/dead/out.log`, is refused because that file is not the
/// session's.
pub fn bound_within(reading: &Baseline, owned: &Owned, workspace: &Path) -> Result<(), String> {
    let n = reading
        .command
        .as_ref()
        .ok_or("there is no parsed command to judge")?;
    if !reading
        .intents
        .iter()
        .all(|i| OWNABLE_WHILE_UNRESOLVED.contains(i))
    {
        return Err("it carries an effect an unknown word could aim anywhere".into());
    }
    let bound = bound_names(n);
    for u in &n.unresolved {
        // An unknown program, an unknown redirection target, an unreadable shape: no stage of this
        // reading says what runs or where the bytes land, so there is nothing to bound it with.
        if !matches!(u.decides, Decides::Argument | Decides::Assignment) {
            return Err(format!(
                "`{}` decides {}, so it is not a value this command makes",
                u.text,
                u.decides.as_str()
            ));
        }
        match &u.construct {
            // The command inside is a stage of this reading, read and placed like any other, so all
            // this word adds is bytes the session's own command produced.
            Construct::CommandSubstitutionValue | Construct::ProcessSubstitutionPath => {}
            // `$((l+10))`: the shell computes it from numbers and names in this same line, and what
            // comes out is an integer, not a place. A `$( )` nested inside is reported as a stage of
            // its own and judged there, which is where such a word gets outside.
            Construct::ArithmeticExpansion => {}
            Construct::ParameterExpansion { name } => {
                if !bound.contains(name.as_str()) {
                    return Err(format!(
                        "`{}` is a value from outside this command, not a loop variable it binds",
                        u.text
                    ));
                }
            }
            // A brace expansion, a heredoc the shell expands, `$'...'`, a compound in an
            // argument, a parse error: nothing in this reading says what the word becomes.
            other => {
                return Err(format!(
                    "{} is not a loop variable or a substitution",
                    other.as_str()
                ));
            }
        }
        // An assignment binds a value: nothing runs and nothing lands because of it. An ARGUMENT is
        // the session's own data only for a program that cannot turn it into a destination or into
        // code to run.
        if u.decides == Decides::Argument {
            let Some(stage) = u.stage.and_then(|i| n.stages.get(i)) else {
                return Err(format!(
                    "`{}` sits in no stage this reading can place",
                    u.text
                ));
            };
            if !unknown_is_data(stage, owned, workspace) {
                return Err(format!(
                    "`{}` is an argument of `{}`, which takes such a word as a destination or as code",
                    u.text,
                    stage.program_name().unwrap_or("a program nobody can name")
                ));
            }
        }
    }
    Ok(())
}

/// The names this command binds for itself: `read`'s operands (its input is a file the command
/// opened, so the values it reads in are the session's own data), every `VAR=` it makes, and the
/// variable of a `for` whose list the command spelled out. A list that was not unrolled - a glob,
/// an expansion, a command's output - binds nothing here, because what it holds is not this
/// command's text, and that stays a widening.
fn bound_names(n: &Normalised) -> BTreeSet<&str> {
    let mut out = BTreeSet::new();
    for a in n
        .assignments
        .iter()
        .chain(n.stages.iter().flat_map(|s| s.assignments.iter()))
    {
        out.insert(a.name.as_str());
    }
    for s in &n.stages {
        if s.program_name() != Some("read") {
            continue;
        }
        out.extend(
            s.argv
                .iter()
                .filter_map(|w| w.literal())
                .filter(|t| !t.starts_with('-')),
        );
    }
    // An unrolled loop variable is substituted on its own pass, so nothing is left of it to judge -
    // except a transform this grammar cannot evaluate, which names a variable the command itself
    // made out of words it spelled. A loop that was NOT unrolled is not on this list.
    out.extend(n.loop_vars.iter().map(String::as_str));
    out
}

/// The programs that may be handed a word nobody can spell out, because they take it as a name to
/// open, a filter to apply, or a target of their own build - never as a place to write. Everything
/// else keeps the widening, which is the safe direction: the ask stands. `git` is deliberately
/// absent, because `git rm "$t"` and `git checkout -- "$t"` write exactly where the word points, and
/// so are the formatters, because `-w` and `-i` rewrite the file named.
const UNKNOWN_IS_DATA: &[&str] = &[
    // Readers: the word names something to open.
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "strings",
    "od",
    "xxd",
    "hexdump",
    "base64",
    "cut",
    "nl",
    "rev",
    "sort",
    "uniq",
    "column",
    "comm",
    "join",
    "paste",
    "expand",
    "unexpand",
    "fold",
    "fmt",
    "colrm",
    "numfmt",
    "tsort",
    "tr",
    "diff",
    "cmp",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "jq",
    "yq",
    "xmllint",
    "zcat",
    "gunzip",
    "wc",
    "file",
    "stat",
    "ls",
    "du",
    "tree",
    "seq",
    // Checksums and the binary readers: the word names something to measure.
    "md5sum",
    "sha1sum",
    "sha256sum",
    "sha512sum",
    "cksum",
    "sum",
    "b2sum",
    "nm",
    "objdump",
    "readelf",
    "size",
    "addr2line",
    "c++filt",
    "ldd",
    // The package's own build and test drivers: their writes are their own tree, and the word is a
    // test name, a package name or a make target.
    "cargo",
    "rustc",
    "make",
    "cmake",
    "ninja",
    "go",
    "npm",
    "pnpm",
    "yarn",
    "dotnet",
    "mix",
    "mvn",
    "gradle",
    // Words printed, never opened.
    "echo",
    "printf",
    "true",
    "false",
    "test",
    "[",
    "[[",
    "expr",
    ":",
    "read",
];

/// The interpreters [`crate::intent::runs_its_arguments`] does not name. Each runs the file its first
/// positional names, so an unknown word in that position is code rather than data.
const RUNS_CODE: [&str; 14] = [
    "python", "python2", "python3", "perl", "ruby", "node", "deno", "bun", "php", "lua", "luajit",
    "Rscript", "julia", "tclsh",
];

/// Whether the program receiving this word can do nothing but read it or filter it.
///
/// A shell or an interpreter is the case worth the walk: `sh "$t"` runs a script nobody can name,
/// while `sh scripts/check.sh $(git diff --name-only)` runs one named literally, inside the session's
/// own tree, and the unknown words are that script's arguments - the same call the gate already
/// admits with the script's body unread.
fn unknown_is_data(stage: &Stage, owned: &Owned, workspace: &Path) -> bool {
    let Some(prog) = stage.program_name() else {
        // Nobody can name the program, so nothing here says what the word becomes.
        return false;
    };
    // `cd` moves the session and opens nothing, so its word is not a destination and not code.
    // Where it lands is judged by the substitution's own operands, which layer A places like any
    // other stage - `cd "$(cat /home/dead/dir)"` still asks, on the `cat`, not on the `cd`.
    if matches!(prog, "cd" | "pushd") {
        return true;
    }
    // `sed` with an unreadable word: only where nothing here can rewrite a file. `-i` and `--in-place`
    // are the write, and `-f` reads a script from a file the word does not name.
    if prog == "sed"
        && !stage.argv.iter().any(|w| {
            w.literal().is_some_and(|t| {
                t == "--in-place"
                    || t == "--file"
                    || (t.starts_with('-') && !t.starts_with("--") && t.contains('i'))
            })
        })
    {
        return true;
    }
    if crate::intent::runs_its_arguments(prog) || RUNS_CODE.contains(&prog) {
        let mut script: Option<&str> = None;
        for w in &stage.argv {
            match w.literal() {
                // A flag, or a literal word after the script: the script's own arguments.
                Some(t) if t.starts_with('-') && t.len() > 1 => {}
                Some(t) if script.is_none() => script = Some(t),
                Some(_) => {}
                // An unresolved word. Data only once the file to run has been named, by a literal
                // path inside what this session owns.
                None => {
                    return script.is_some_and(|s| {
                        s.contains('/') && {
                            let p = Path::new(s);
                            let abs = if p.is_absolute() {
                                p.to_path_buf()
                            } else {
                                workspace.join(p)
                            };
                            owned.covers(&abs).is_some()
                        }
                    });
                }
            }
        }
        return false;
    }
    crate::intent::is_box_fact(prog) || UNKNOWN_IS_DATA.contains(&prog)
}

/// Every stage of this reading prints the machine's own state, and none of them is a program this
/// table has never heard of.
fn all_box_facts(reading: &Baseline) -> bool {
    let Some(n) = &reading.command else {
        return false;
    };
    !n.stages.is_empty()
        && n.stages.iter().all(|s| match s.program_name() {
            Some(p) => crate::intent::is_box_fact(p),
            None => false,
        })
}

#[cfg(test)]
mod tests;
